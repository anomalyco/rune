//! Tests for `brightness` and `color_matrix` propagation and ancestor-filter isolation in
//! subtree captures (`Runtime::capture_subtree_pixels`, `Runtime::paint_subtree_at_scale`, and
//! `Renderer::capture_subtree_pixels`).

#[cfg(not(target_arch = "wasm32"))]
use super::tests::{
    assert_capture_matches_crop, crop_straight_rgba, redraw_live_without_resetting_layers,
};
use super::tests::pixel_at;
use crate::{Color, El, Env, Runtime, el};

#[test]
fn subtree_capture_applies_own_brightness_and_color_matrix_without_ancestor_leak() {
    use crate::color_matrix::ColorMatrix;

    fn make_card() -> El {
        el().key("card")
            .absolute(20.0, 20.0)
            .size(60.0, 40.0)
            .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
            .brightness(0.5)
            .color_matrix(ColorMatrix::grayscale(1.0))
            .child(
                el().absolute(30.0, 10.0)
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .brightness(0.8),
            )
    }

    for srgb_blend in [true, false] {
        let mut rt = Runtime::new(
            (),
            |_, _| {
                el().w_full()
                    .h_full()
                    .child(
                        el().absolute(0.0, 0.0)
                            .size(120.0, 80.0)
                            .brightness(0.4)
                            .color_matrix(ColorMatrix::invert(1.0))
                            .child(make_card()),
                    )
            },
            (120.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);
        let live_before = rt.instances.clone();

        let mut rt_ref = Runtime::new(
            (),
            |_, _| el().w_full().h_full().child(make_card()),
            (120.0, 80.0),
            Env::new(true, 1.0),
        );
        rt_ref.set_srgb_blend(srgb_blend);
        rt_ref.frame(0.0);

        let prepared = rt.core_mut().prepare_subtree_capture("card").expect("filtered prepare_subtree_capture");
        let prepared_ref = rt_ref.core_mut().prepare_subtree_capture("card").expect("reference prepare_subtree_capture");
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&prepared.instances),
            bytemuck::cast_slice::<_, u8>(&prepared_ref.instances),
            "srgb_blend={srgb_blend}: ancestor brightness/color_matrix must not leak into prepared capture"
        );
        let exp_card = if srgb_blend { 0.2126 * 0.5 } else { crate::color::srgb_decode(0.2126 * 0.5) };
        let exp_badge = if srgb_blend { 0.4 } else { crate::color::srgb_decode(0.4) };
        let rects: Vec<_> = prepared.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).collect();
        assert_eq!(rects.len(), 2, "srgb_blend={srgb_blend}: expected card and badge rects");
        for ch in 0..3 {
            assert!(
                (rects[0].fill[ch] - exp_card).abs() <= 2e-3,
                "srgb_blend={srgb_blend}: card ch {ch} expected {exp_card}, got {:?}",
                rects[0].fill
            );
            assert!(
                (rects[1].fill[ch] - exp_badge).abs() <= 2e-3,
                "srgb_blend={srgb_blend}: badge ch {ch} expected {exp_badge}, got {:?}",
                rects[1].fill
            );
        }

        if srgb_blend {
            let captured = rt.capture_subtree_pixels("card").expect("filtered subtree capture");
            let expected = rt_ref.capture_subtree_pixels("card").expect("reference subtree capture");
            assert_eq!(captured.size(), (60, 40));
            assert_eq!(expected.size(), (60, 40));

            let checked = captured.with_rgba(|w, h, actual| {
                let ref_checked = expected.with_rgba(|ew, eh, exp| {
                    assert_eq!((w, h), (ew, eh));
                    assert_eq!(actual, exp, "ancestor brightness/color_matrix must not leak");
                });
                assert!(ref_checked.is_some());
                // Pure red * brightness(0.5) -> sRGB (0.5, 0, 0) -> grayscale(1.0) luma ~0.1063 (~27/255).
                let card_px = pixel_at(actual, w, 10, 20);
                assert_eq!(card_px[3], 255);
                assert!(
                    card_px[0].abs_diff(27) <= 2 && card_px[0].abs_diff(card_px[1]) <= 1 && card_px[1].abs_diff(card_px[2]) <= 1,
                    "card pixel must reflect own brightness(0.5)+grayscale(1.0), got {card_px:?}"
                );
                // Child white * inherited brightness(0.5) * own brightness(0.8) = 0.4 (~102/255).
                let badge_px = pixel_at(actual, w, 40, 20);
                assert_eq!(badge_px[3], 255);
                assert!(
                    badge_px[0].abs_diff(102) <= 2 && badge_px[0].abs_diff(badge_px[1]) <= 1 && badge_px[1].abs_diff(badge_px[2]) <= 1,
                    "child badge must inherit root brightness & color_matrix, got {badge_px:?}"
                );
            });
            assert!(checked.is_some());
        }

        // Scaled isolated subtree capture must also drop outside ancestor brightness/color_matrix.
        let scaled = rt.paint_subtree_at_scale("card", 2.0).expect("scaled subtree under filtered ancestor");
        let scaled_ref = rt_ref.paint_subtree_at_scale("card", 2.0).expect("scaled reference subtree");
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&scaled.instances),
            bytemuck::cast_slice::<_, u8>(&scaled_ref.instances),
            "srgb_blend={srgb_blend}: paint_subtree_at_scale must ignore outside ancestor filters"
        );
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&rt.instances),
            bytemuck::cast_slice::<_, u8>(&live_before),
            "srgb_blend={srgb_blend}: live instances must remain untouched"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_subtree_capture_matches_full_frame_for_brightness_and_color_matrix() {
    use crate::color_matrix::ColorMatrix;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};

    fn make_card() -> El {
        el().key("card")
            .absolute(40.0, 20.0)
            .size(60.0, 40.0)
            .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
            .brightness(0.5)
            .color_matrix(ColorMatrix::sepia(1.0))
            .child(
                el().absolute(30.0, 10.0)
                    .size(20.0, 20.0)
                    .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 })
                    .brightness(1.2),
            )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let scale = 2u32;

    for (srgb_blend, format, label) in [
        (true, OFFSCREEN_FORMAT, "srgb_blend"),
        (false, OFFSCREEN_FORMAT_LINEAR, "linear_blend"),
    ] {
        let mut rt = Runtime::new(
            (),
            |_, _| el().size(140.0, 80.0).child(make_card()),
            (140.0, 80.0),
            Env::new(true, scale as f32),
        );
        rt.transparent = true;
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);

        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_srgb_blend(srgb_blend);
        let target = Offscreen::with_format(&gpu.device, 140 * scale, 80 * scale, format);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let full_rgba = target.read(&gpu.device);
        let expected = crop_straight_rgba(
            &full_rgba,
            140 * scale,
            (40 * scale, 20 * scale),
            (60 * scale, 40 * scale),
            format.is_srgb(),
        );

        let captured = renderer
            .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card")
            .expect("GPU brightness+color_matrix subtree capture must succeed");
        assert_capture_matches_crop(&captured, &expected, (60 * scale, 40 * scale), label);

        // Sanity-check sepia + brightness(0.5) actually transformed red and green fills.
        let checked = captured.with_rgba(|w, _h, rgba| {
            let bg = pixel_at(rgba, w, 10 * scale, 20 * scale);
            assert!(
                bg[0] > bg[1] && bg[1] > bg[2] && bg[2] > 20 && bg[0] < 70 && bg[3] == 255,
                "{label}: card fill should be dimmed sepia (~[50,44,35,255]), got {bg:?}"
            );
            let child = pixel_at(rgba, w, 40 * scale, 20 * scale);
            assert!(
                child[0] > child[1] && child[1] > child[2] && child[2] > 65 && child[3] == 255,
                "{label}: child fill should inherit sepia and composed brightness, got {child:?}"
            );
        });
        assert!(checked.is_some());

        // Under a dimmed/inverted ancestor, isolated GPU capture still matches unfiltered crop.
        let mut rt_anc = Runtime::new(
            (),
            |_, _| {
                el().size(140.0, 80.0).child(
                    el().absolute(0.0, 0.0)
                        .size(140.0, 80.0)
                        .brightness(0.3)
                        .color_matrix(ColorMatrix::invert(1.0))
                        .child(make_card()),
                )
            },
            (140.0, 80.0),
            Env::new(true, scale as f32),
        );
        rt_anc.transparent = true;
        rt_anc.set_srgb_blend(srgb_blend);
        rt_anc.frame(0.0);

        let isolated = renderer
            .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt_anc, "card")
            .expect("GPU subtree capture under filtered ancestor must succeed");
        assert_capture_matches_crop(&isolated, &expected, (60 * scale, 40 * scale), &format!("{label} ancestor"));

        let after_live = redraw_live_without_resetting_layers(&gpu, &mut renderer, &target, &mut rt);
        assert_eq!(after_live, full_rgba, "{label}: live frame must remain untouched");
    }
}

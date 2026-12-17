//! Unit and GPU regression tests for whole-frame and target-range draw helpers in `draw::frame`.

#![forbid(unsafe_code)]

use rune_gpu::{Color, LoadOp};

use super::{load_is_opaque, target_range_opens_pass};

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn target_range_opens_pass_preserves_clears_timestamps_and_tail_surfaces() {
    // Non-empty ranges always open a pass, even when preserving the target with no timestamps or surfaces.
    assert!(target_range_opens_pass(&(0..1), 4, true, false, false));
    assert!(target_range_opens_pass(&(2..4), 4, true, false, false));

    // Empty prefix ranges skip only when preserving without timestamps (tail surfaces are excluded).
    assert!(target_range_opens_pass(&(0..0), 4, false, false, false));
    assert!(target_range_opens_pass(&(0..0), 4, true, true, false));
    assert!(!target_range_opens_pass(&(0..0), 4, true, false, false));
    assert!(!target_range_opens_pass(&(0..0), 4, true, false, true));

    // Empty interior ranges follow the same rule.
    assert!(target_range_opens_pass(&(2..2), 4, false, false, false));
    assert!(target_range_opens_pass(&(2..2), 4, true, true, false));
    assert!(!target_range_opens_pass(&(2..2), 4, true, false, false));
    assert!(!target_range_opens_pass(&(2..2), 4, true, false, true));

    // Empty tail ranges (`count..count`) open for active surfaces, non-preserving loads, or timestamps.
    assert!(!target_range_opens_pass(&(4..4), 4, true, false, false));
    assert!(target_range_opens_pass(&(4..4), 4, true, false, true));
    assert!(target_range_opens_pass(&(4..4), 4, false, false, false));
    assert!(target_range_opens_pass(&(4..4), 4, true, true, false));

    assert!(!target_range_opens_pass(&(0..0), 0, true, false, false));
    assert!(target_range_opens_pass(&(0..0), 0, true, false, true));
    assert!(target_range_opens_pass(&(0..0), 0, false, false, false));
    assert!(target_range_opens_pass(&(0..0), 0, true, true, false));

    // Empty past-the-end ranges do not match the tail-surface slot.
    assert!(!target_range_opens_pass(&(5..5), 4, true, false, true));

    // Inverted ranges never open solely for tail surfaces (even when `end == count`),
    // while still honoring non-preserving loads and timestamps.
    assert!(!target_range_opens_pass(&(6..5), 5, true, false, true));
    assert!(!target_range_opens_pass(&(6..5), 5, true, false, false));
    assert!(target_range_opens_pass(&(6..5), 5, false, false, false));
    assert!(target_range_opens_pass(&(6..5), 5, true, true, false));

    assert!(!target_range_opens_pass(&(4..2), 5, true, false, true));
    assert!(!target_range_opens_pass(&(4..2), 5, true, false, false));
    assert!(target_range_opens_pass(&(4..2), 5, false, false, false));
    assert!(target_range_opens_pass(&(4..2), 5, true, true, false));
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn plan_target_range_classifies_empty_interior_tail_and_inverted_ranges() {
    use super::{TargetRangePlan, plan_target_range};

    // Preserving empty and inverted ranges without timestamps or tail surfaces skip.
    assert_eq!(plan_target_range(0..0, 4, true, false, false), TargetRangePlan::Skip);
    assert_eq!(plan_target_range(2..2, 4, true, false, true), TargetRangePlan::Skip);
    assert_eq!(plan_target_range(4..4, 4, true, false, false), TargetRangePlan::Skip);
    assert_eq!(plan_target_range(5..4, 4, true, false, true), TargetRangePlan::Skip);

    // Non-empty ranges always validate and draw.
    assert_eq!(
        plan_target_range(1..3, 4, true, false, false),
        TargetRangePlan::Draw { start: 1, end: 3 },
    );

    // Exact tail `count..count` draws only when active native surfaces are present.
    assert_eq!(
        plan_target_range(4..4, 4, true, false, true),
        TargetRangePlan::Draw { start: 4, end: 4 },
    );
    assert_eq!(
        plan_target_range(4..4, 4, false, false, false),
        TargetRangePlan::EmptyPass { end: 4 },
    );

    // Empty interior and inverted ranges open an empty pass (skipping layer-split validation)
    // and inverted `count + 1..count` is never promoted to the tail-surface draw path.
    assert_eq!(
        plan_target_range(2..2, 4, false, false, true),
        TargetRangePlan::EmptyPass { end: 2 },
    );
    assert_eq!(
        plan_target_range(2..2, 4, true, true, false),
        TargetRangePlan::EmptyPass { end: 2 },
    );
    assert_eq!(
        plan_target_range(5..4, 4, false, false, true),
        TargetRangePlan::EmptyPass { end: 4 },
    );
    assert_eq!(
        plan_target_range(6..5, 4, false, false, false),
        TargetRangePlan::EmptyPass { end: 5 },
    );
}

#[test]
fn load_is_opaque_requires_clear_alpha_at_least_one() {
    assert!(!load_is_opaque(&LoadOp::Load));
    assert!(!load_is_opaque(&LoadOp::Clear(Color::TRANSPARENT)));
    assert!(!load_is_opaque(&LoadOp::Clear(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 })));
    assert!(!load_is_opaque(&LoadOp::Clear(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.999_999 })));
    assert!(!load_is_opaque(&LoadOp::Clear(Color { r: 0.0, g: 0.0, b: 0.0, a: -1.0 })));
    assert!(!load_is_opaque(&LoadOp::Clear(Color { r: 1.0, g: 1.0, b: 1.0, a: f64::NAN })));

    assert!(load_is_opaque(&LoadOp::Clear(Color::BLACK)));
    assert!(load_is_opaque(&LoadOp::Clear(Color::WHITE)));
    assert!(load_is_opaque(&LoadOp::Clear(Color { r: 0.2, g: 0.4, b: 0.6, a: 1.5 })));
    assert!(load_is_opaque(&LoadOp::Clear(Color { r: 0.0, g: 0.0, b: 0.0, a: f64::INFINITY })));
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use std::sync::atomic::Ordering;

    use rune_text::Atlas;

    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer};

    fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        #[cfg(target_os = "windows")]
        {
            desc.backends = rune_gpu::Backends::DX12;
        }
        desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
        let instance = rune_gpu::Instance::new(desc);
        let pick = match rune_gpu::pick::pick(&instance, None, false) {
            Ok(pick) => pick,
            Err(err) => {
                rune_gpu::skip_test_without_gpu(&err);
                return None;
            }
        };
        let limits = rune_gpu::Limits::downlevel_defaults()
            .using_resolution(pick.adapter.limits())
            .using_alignment(pick.adapter.limits());
        let (device, queue) =
            rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
                label: Some("rune-render-frame-test"),
                required_features: rune_gpu::backend::free_features(&pick.adapter),
                required_limits: limits,
                memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                ..Default::default()
            }))
            .expect("request_device failed for draw/frame test");
        Some((device, queue))
    }

    fn plain_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
        Instance {
            rect,
            radii: [0.0; 4],
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)]
    fn draw_keeps_unsubmitted_flush_latched_and_empty_prefix_clear_executes() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let mut atlas = Atlas::new();
        let target = Offscreen::new(&device, 8, 8);
        let instances = [
            plain_rect([0.0, 0.0, 8.0, 8.0], [1.0, 0.0, 0.0, 1.0]),
            plain_rect([0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 1.0, 1.0]),
        ];
        renderer.prepare(&device, &queue, &mut atlas, &instances, (8, 8));

        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        assert!(
            renderer.uploads.unsubmitted_flush.load(Ordering::Acquire),
            "draw must keep unsubmitted_flush latched until the encoder is submitted",
        );
        renderer.submit(&queue, enc);
        assert!(
            !renderer.uploads.unsubmitted_flush.load(Ordering::Acquire),
            "submit must clear unsubmitted_flush",
        );

        // An empty prefix `Clear` range (`0..0` of 2) must still open a pass and clear the target.
        renderer.reset_frame_draw_stats();
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw_target_range_with(
            &mut enc,
            &target.view,
            OFFSCREEN_FORMAT,
            rune_gpu::LoadOp::Clear(rune_gpu::Color::GREEN),
            0..0,
            &mut |_, _| {},
        );
        let clear_stats = renderer.take_frame_draw_stats();
        assert_eq!(clear_stats.render_passes, 1, "empty prefix Clear must open a render pass");
        assert_eq!(clear_stats.draw_calls, 0, "empty prefix Clear must emit zero draw calls");
        target.copy(&mut enc);
        renderer.submit(&queue, enc);
        let pixels = target.read(&device);
        assert_eq!(pixels.len(), 8 * 8 * 4);
        assert!(
            pixels.chunks_exact(4).all(|px| px == [0, 255, 0, 255]),
            "empty prefix Clear must overwrite prior pixels with green",
        );

        // Preserving empty and inverted ranges with no timestamps or active surfaces skip passes.
        renderer.reset_frame_draw_stats();
        let mut enc = device.create_command_encoder(&Default::default());
        for range in [0..0, 2..2, 2..1] {
            renderer.draw_target_range_with(
                &mut enc,
                &target.view,
                OFFSCREEN_FORMAT,
                rune_gpu::LoadOp::Load,
                range,
                &mut |_, _| {},
            );
        }
        let load_stats = renderer.take_frame_draw_stats();
        assert_eq!(load_stats.render_passes, 0, "preserving empty ranges must skip passes");
        assert_eq!(load_stats.draw_calls, 0);
        target.copy(&mut enc);
        renderer.submit(&queue, enc);
        let preserved = target.read(&device);
        assert!(
            preserved.chunks_exact(4).all(|px| px == [0, 255, 0, 255]),
            "skipped preserving ranges must leave prior pixels intact",
        );

        // An inverted `Clear` range normalizes to `end..end` without panicking and executes the clear.
        renderer.reset_frame_draw_stats();
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw_target_range_with(
            &mut enc,
            &target.view,
            OFFSCREEN_FORMAT,
            rune_gpu::LoadOp::Clear(rune_gpu::Color::BLUE),
            2..1,
            &mut |_, _| {},
        );
        let inverted_stats = renderer.take_frame_draw_stats();
        assert_eq!(inverted_stats.render_passes, 1, "inverted Clear must open a render pass");
        assert_eq!(inverted_stats.draw_calls, 0, "inverted Clear must emit zero draw calls");
        target.copy(&mut enc);
        renderer.submit(&queue, enc);
        let pixels = target.read(&device);
        assert!(
            pixels.chunks_exact(4).all(|px| px == [0, 0, 255, 255]),
            "inverted Clear must overwrite prior pixels with blue",
        );
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)]
    fn empty_interior_clear_inside_layer_and_oob_range_rejection() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let mut atlas = Atlas::new();
        let target = Offscreen::new(&device, 8, 8);
        let layer_instances = [
            Instance::begin_layer(
                [0.0, 0.0, 8.0, 8.0],
                [0.0, 0.0, 8.0, 8.0],
                LayerSpec { opacity: 0.5, ..LayerSpec::default() },
            ),
            plain_rect([1.0, 1.0, 6.0, 6.0], [1.0, 0.0, 0.0, 1.0]),
            plain_rect([2.0, 2.0, 4.0, 4.0], [0.0, 0.0, 1.0, 1.0]),
            Instance::end_layer(),
        ];
        renderer.prepare(&device, &queue, &mut atlas, &layer_instances, (8, 8));
        assert!(
            renderer.layers_fx().plan.iter().any(|l| l.begin == 0 && l.end == 3),
            "expected planned layer scope covering 0..=3",
        );

        // `validate_layer_range` still rejects splitting a layer scope or exceeding `self.count`.
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                renderer.validate_layer_range(&(2..2));
            }))
            .is_err(),
            "validate_layer_range must reject interior layer boundary 2..2",
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                renderer.validate_layer_range(&(0..5));
            }))
            .is_err(),
            "validate_layer_range must reject range.end > count",
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                renderer.validate_layer_range(&(5..4));
            }))
            .is_err(),
            "validate_layer_range must reject range.start > count",
        );

        // Empty interior `Clear` (`2..2` inside `0..=3`) opens and clears without panicking.
        renderer.reset_frame_draw_stats();
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw_target_range_with(
            &mut enc,
            &target.view,
            OFFSCREEN_FORMAT,
            rune_gpu::LoadOp::Clear(rune_gpu::Color::RED),
            2..2,
            &mut |_, _| {},
        );
        let stats = renderer.take_frame_draw_stats();
        assert_eq!(stats.render_passes, 1);
        assert_eq!(stats.draw_calls, 0);
        target.copy(&mut enc);
        renderer.submit(&queue, enc);
        assert!(target.read(&device).chunks_exact(4).all(|px| px == [255, 0, 0, 255]));

        // Empty tail `Clear` (`4..4` with no active surfaces) and inverted `4..2` inside the layer
        // also open empty passes and clear cleanly without panicking.
        for (range, color, expected) in [
            (4..4, rune_gpu::Color::GREEN, [0, 255, 0, 255]),
            (4..2, rune_gpu::Color::BLUE, [0, 0, 255, 255]),
        ] {
            renderer.reset_frame_draw_stats();
            let mut enc = device.create_command_encoder(&Default::default());
            renderer.draw_target_range_with(
                &mut enc,
                &target.view,
                OFFSCREEN_FORMAT,
                rune_gpu::LoadOp::Clear(color),
                range,
                &mut |_, _| {},
            );
            let stats = renderer.take_frame_draw_stats();
            assert_eq!(stats.render_passes, 1);
            assert_eq!(stats.draw_calls, 0);
            target.copy(&mut enc);
            renderer.submit(&queue, enc);
            assert!(target.read(&device).chunks_exact(4).all(|px| px == expected));
        }

        // Out-of-bounds empty/inverted/non-empty ranges and non-empty layer splits are rejected
        // under both Clear and Load (bounds are checked before skipping preserving empty ranges).
        for load in [rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), rune_gpu::LoadOp::Load] {
            for bad_range in [5..5, 6..5, 5..4, 0..5, 0..2] {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut enc = device.create_command_encoder(&Default::default());
                    renderer.draw_target_range_with(
                        &mut enc,
                        &target.view,
                        OFFSCREEN_FORMAT,
                        load,
                        bad_range.clone(),
                        &mut |_, _| {},
                    );
                }));
                assert!(
                    res.is_err(),
                    "expected draw_target_range_with({load:?}, {bad_range:?}) to panic",
                );
            }
        }
    }
}

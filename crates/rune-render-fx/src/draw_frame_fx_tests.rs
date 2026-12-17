//! GPU regression test for target-range draw helpers with an active offscreen layer scope, moved
//! from `rune-render-core::draw::frame_tests` so `rune-render-core` carries zero `rune-render-fx`
//! dev-dependency.

#![forbid(unsafe_code)]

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
            label: Some("rune-render-fx-draw-frame-test"),
            required_features: rune_gpu::backend::free_features(&pick.adapter),
            required_limits: limits,
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .expect("request_device failed for draw/frame FX test");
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
fn empty_interior_clear_inside_layer_and_oob_range_rejection() {
    crate::install_fx_bootstrap();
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
        renderer.layers.plan.iter().any(|l| l.begin == 0 && l.end == 3),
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

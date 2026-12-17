//! Unit tests for glyph-scoped `LayerRenderSig.atlas_gen` invalidation across
//! `update_layer_render_reuse` and `sync_kept_layer_reuse`.

#![cfg(not(target_arch = "wasm32"))]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use bytemuck::Zeroable;

use crate::{Instance, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer};

struct LiveHostHooks;

impl crate::HostDeviceHooks for LiveHostHooks {
    fn is_lost(&self) -> bool { false }
    fn error_gen(&self) -> u64 { 0 }
    #[cfg(not(target_arch = "wasm32"))]
    fn is_lost_or_terminal_failed(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
}

fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 0.0],
        uv: [0.0, 0.0, 0.05, 0.05],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn glyph_free_layers_survive_atlas_content_gen_bump_while_glyph_layers_invalidate() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (256u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();

    // 3 isolated layers:
    //   0: pure vector (no Kind::Glyph)
    //   1: direct Kind::Glyph child
    //   2: outer vector layer containing a nested child layer with Kind::Glyph (plan index 3)
    let build_scene = |alpha: f32| {
        vec![
            Instance::begin_layer(
                [10.0, 10.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            rect_inst([10.0, 10.0, 40.0, 40.0], [0.2, 0.6, 0.9, 1.0]),
            Instance::end_layer(),
            Instance::begin_layer(
                [70.0, 10.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            glyph_inst([74.0, 14.0, 16.0, 16.0]),
            Instance::end_layer(),
            Instance::begin_layer(
                [130.0, 10.0, 60.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            rect_inst([130.0, 10.0, 60.0, 40.0], [0.1, 0.2, 0.3, 1.0]),
            Instance::begin_layer(
                [136.0, 14.0, 24.0, 24.0],
                NO_CLIP,
                LayerSpec { opacity: 0.7, ..Default::default() },
            ),
            glyph_inst([138.0, 16.0, 12.0, 12.0]),
            Instance::end_layer(),
            Instance::end_layer(),
        ]
    };

    // Frame 1: seed and confirm all offscreen targets.
    let frame1 = build_scene(0.5);
    renderer.prepare(&device, &queue, &mut atlas, &frame1, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);

    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[1].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[2].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);

    // Bump global glyph atlas content generation (e.g. an unrelated hover tooltip rasterized a glyph).
    renderer.layers.bump_atlas_content_gen();

    // Frame 2 (kept-layer fast path: identical scene): glyph-free layer 0 stays skipped;
    // direct-glyph layer 1 and nested-glyph parent layer 2 both invalidate and re-render.
    renderer.prepare(&device, &queue, &mut atlas, &frame1, size);
    assert!(
        renderer.layers_fx().targets[0].as_ref().unwrap().skip_render,
        "kept-layer fast path must keep glyph-free layer skipped after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[1].as_ref().unwrap().skip_render,
        "kept-layer fast path must invalidate direct glyph layer after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[2].as_ref().unwrap().skip_render,
        "kept-layer fast path must invalidate parent of nested glyph layer after atlas bump",
    );
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);

    // Frame 3: re-seed live `rendered_sig` on layers 1 & 2 at the new atlas generation.
    let frame3 = build_scene(0.75);
    renderer.prepare(&device, &queue, &mut atlas, &frame3, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);
    assert_eq!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[1].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);
    assert_ne!(renderer.layers_fx().targets[2].as_ref().unwrap().rendered_sig.unwrap().atlas_gen, 0);

    // Frame 4: bump atlas generation and mutate layer opacity so full `update_layer_render_reuse`
    // runs against live `Some(sig)` targets (glyph-free stays skipped; glyph-bearing invalidates).
    renderer.layers.bump_atlas_content_gen();
    let frame4 = build_scene(0.85);
    renderer.prepare(&device, &queue, &mut atlas, &frame4, size);
    assert!(
        renderer.layers_fx().targets[0].as_ref().unwrap().skip_render,
        "update_layer_render_reuse must keep glyph-free layer skipped after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[1].as_ref().unwrap().skip_render,
        "update_layer_render_reuse must invalidate direct glyph layer after atlas bump",
    );
    assert!(
        !renderer.layers_fx().targets[2].as_ref().unwrap().skip_render,
        "update_layer_render_reuse must invalidate parent of nested glyph layer after atlas bump",
    );
}

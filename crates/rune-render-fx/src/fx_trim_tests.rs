//! Mixed core + FX trim signature and retained-layer pool drain regression tests moved from
//! `rune-render-core` so `rune-render-core` carries zero `rune-render-fx` dev-dependency.

#[test]
fn fx_trim_entrypoints_keep_expected_signatures() {
    let _blur_give_back: fn(&mut crate::backdrop_blur::BackdropBlur) =
        crate::backdrop_blur::BackdropBlur::give_back;
    let _blur_drop_shader: fn(&mut crate::backdrop_blur::BackdropBlur) =
        crate::backdrop_blur::BackdropBlur::drop_shader_module;
    let _trim_spare_aged: fn(&mut crate::layers::Layers, u64, u64, usize, u64) =
        crate::layers::Layers::trim_spare_aged;
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_drains_cached_layer_pools_and_damage_volatile_requires_confirmed_idle_device() {
    use bytemuck::Zeroable;
    use rune_gpu::PurgeableState;

    use crate::RendererFxAccessExt as _;
    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    crate::install_fx_bootstrap();

    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else {
        return;
    };

    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let mut renderer = crate::Renderer::new(&device, format);
    let mut cached_begin = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    cached_begin.params[3] = 1.0;
    cached_begin.radii = crate::pack_u64_f32(42);
    cached_begin.uv = crate::pack_u64_f32(1);
    let rect = Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let cached = [cached_begin, rect, Instance::end_layer()];
    let plain = [rect];
    renderer.prepare_layers(&device, &queue, &cached, (128, 128));
    renderer.prepare_layers(&device, &queue, &plain, (128, 128));
    assert!(!renderer.layers_fx().retained.is_empty());

    let mut resident = rune_core::HashMap::default();
    resident.insert(42u64, 1u64);
    let images = rune_image::pixels::ImageAtlas::default();
    renderer.give_back(false, &mut resident, &images);
    assert!(renderer.layers_fx().retained.is_empty());
    assert!(renderer.layers_fx().spare.is_empty());
    assert!(!resident.contains_key(&42));

    assert!(!renderer.mark_damage_retained_volatile());
    assert!(!renderer.promote_damage_retained_with(|_| Some(PurgeableState::Empty)));
}

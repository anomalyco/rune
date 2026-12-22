#[cfg(not(target_arch = "wasm32"))]
use crate::{
    CommandEncoderDescriptor, Device, DeviceDescriptor, Extent3d, Instance, InstanceDescriptor,
    Queue, RequestAdapterOptions, Texture, TextureDescriptor, TextureDimension, TextureFormat,
};

#[cfg(not(target_arch = "wasm32"))]
use super::super::{MipmapGenerator, RENDER_DOWNSAMPLE_USAGES, generate_mipmaps};
#[cfg(not(target_arch = "wasm32"))]
use super::{DeviceMipmapCache, DownsampleCore, Shared};

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn mipmap_generator_and_device_cache_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MipmapGenerator>();
    assert_send_sync::<Device>();
    assert_send_sync::<DeviceMipmapCache>();
    assert_send_sync::<Shared<DownsampleCore>>();
}

#[cfg(not(target_arch = "wasm32"))]
fn open_test_device() -> Option<(Device, Queue)> {
    #[cfg(feature = "test-gpu-noop")]
    let desc = {
        let mut desc = InstanceDescriptor::new_without_display_handle();
        desc.backends = crate::Backends::NOOP;
        desc.backend_options.noop.enable = true;
        desc
    };
    #[cfg(not(feature = "test-gpu-noop"))]
    let desc = InstanceDescriptor::new_without_display_handle();
    let instance = Instance::new(desc);
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn make_srgb_tex(device: &Device, format: TextureFormat) -> Texture {
    device.create_texture(&TextureDescriptor {
        label: Some("mipmap cache test"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 2,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: RENDER_DOWNSAMPLE_USAGES,
        view_formats: &[],
    })
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn device_cache_shares_pipelines_across_generators_and_clears_on_destroy() {
    let Some((d1, _q1)) = open_test_device() else {
        #[cfg(feature = "test-gpu-noop")]
        panic!("noop device must open");
        #[cfg(not(feature = "test-gpu-noop"))]
        return;
    };
    // sRGB selects `Strategy::RenderPass` on every backend, including native Metal.
    let tex_rgba = make_srgb_tex(&d1, TextureFormat::Rgba8UnormSrgb);
    let tex_bgra = make_srgb_tex(&d1, TextureFormat::Bgra8UnormSrgb);

    let mut gen_a = MipmapGenerator::new(&d1);
    assert!(d1.mipmap_cache().cache_id().is_none());
    assert_eq!(gen_a.cached_pipeline_count(), 0);
    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(gen_a.generate(&mut enc, &tex_rgba), Ok(()));
    }
    let id_a = d1.mipmap_cache().cache_id().expect("cache populated");
    let shader_a = d1.mipmap_cache().shader_for_test().expect("shader cached");
    let pipe_rgba_a = d1
        .mipmap_cache()
        .pipeline_for_test(TextureFormat::Rgba8UnormSrgb)
        .expect("rgba pipeline cached");
    assert_eq!(gen_a.cached_pipeline_count(), 1);

    // Distinct generator created from a cloned `Device` shares the exact same core and pipeline.
    let d1_clone = d1.clone();
    let mut gen_b = MipmapGenerator::new(&d1_clone);
    assert_eq!(gen_b.cached_pipeline_count(), 1);
    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(gen_b.generate(&mut enc, &tex_rgba), Ok(()));
    }
    assert_eq!(d1.mipmap_cache().cache_id(), Some(id_a));
    assert_eq!(d1.mipmap_cache().shader_for_test().as_ref(), Some(&shader_a));
    assert_eq!(
        d1.mipmap_cache().pipeline_for_test(TextureFormat::Rgba8UnormSrgb).as_ref(),
        Some(&pipe_rgba_a),
    );
    assert_eq!(gen_b.cached_pipeline_count(), 1);

    // Dropping every `MipmapGenerator` keeps the per-device cache warm for `generate_mipmaps`.
    drop((gen_a, gen_b));
    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(generate_mipmaps(&d1, &mut enc, &tex_rgba), Ok(()));
        assert_eq!(generate_mipmaps(&d1, &mut enc, &tex_bgra), Ok(()));
    }
    assert_eq!(d1.mipmap_cache().cache_id(), Some(id_a));
    assert_eq!(d1.mipmap_cache().shader_for_test().as_ref(), Some(&shader_a));
    assert_eq!(d1.mipmap_cache().pipeline_count(), 2);
    let pipe_bgra = d1
        .mipmap_cache()
        .pipeline_for_test(TextureFormat::Bgra8UnormSrgb)
        .expect("bgra pipeline cached");
    assert_eq!(
        d1.mipmap_cache().pipeline_for_test(TextureFormat::Rgba8UnormSrgb).as_ref(),
        Some(&pipe_rgba_a),
    );
    assert_ne!(pipe_bgra, pipe_rgba_a);

    // Mismatched `clear_if_id` is a no-op.
    d1.mipmap_cache().clear_if_id(id_a.wrapping_add(1));
    assert_eq!(d1.mipmap_cache().cache_id(), Some(id_a));
    assert_eq!(d1.mipmap_cache().pipeline_count(), 2);

    // Separate device gets its own cache generation and pipeline, unaffected by `d1.destroy()`.
    if let Some((d2, _q2)) = open_test_device() {
        let tex_d2 = make_srgb_tex(&d2, TextureFormat::Rgba8UnormSrgb);
        {
            let mut enc = d2.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(generate_mipmaps(&d2, &mut enc, &tex_d2), Ok(()));
        }
        let id_2 = d2.mipmap_cache().cache_id().expect("d2 cache populated");
        let pipe_2 = d2
            .mipmap_cache()
            .pipeline_for_test(TextureFormat::Rgba8UnormSrgb)
            .expect("d2 pipeline cached");
        assert_ne!(id_2, id_a);
        assert_ne!(pipe_2, pipe_rgba_a);

        d1.destroy();
        assert!(d1.mipmap_cache().cache_id().is_none());
        assert_eq!(d1.mipmap_cache().pipeline_count(), 0);
        assert!(d1_clone.mipmap_cache().cache_id().is_none());
        assert_eq!(d2.mipmap_cache().cache_id(), Some(id_2));
        assert_eq!(d2.mipmap_cache().pipeline_count(), 1);

        // Matching `clear_if_id` clears `d2`; subsequent use compiles a fresh generation.
        d2.mipmap_cache().clear_if_id(id_2);
        assert!(d2.mipmap_cache().cache_id().is_none());
        {
            let mut enc = d2.create_command_encoder(&CommandEncoderDescriptor::default());
            assert_eq!(generate_mipmaps(&d2, &mut enc, &tex_d2), Ok(()));
        }
        let id_2_new = d2.mipmap_cache().cache_id().expect("d2 rebuilt");
        let pipe_2_new = d2
            .mipmap_cache()
            .pipeline_for_test(TextureFormat::Rgba8UnormSrgb)
            .expect("d2 pipeline rebuilt");
        assert_ne!(id_2_new, id_2);
        assert_ne!(pipe_2_new, pipe_2);
    } else {
        #[cfg(feature = "test-gpu-noop")]
        panic!("second noop device must open");
        #[cfg(not(feature = "test-gpu-noop"))]
        {
            d1.destroy();
            assert!(d1.mipmap_cache().cache_id().is_none());
            assert_eq!(d1.mipmap_cache().pipeline_count(), 0);
            assert!(d1_clone.mipmap_cache().cache_id().is_none());
        }
    }
}

#[cfg(all(feature = "test-gpu-noop", not(target_arch = "wasm32")))]
#[test]
fn noop_device_cache_counts_stay_bounded_and_drop_without_cycle() {
    use core::sync::atomic::Ordering;
    use std::sync::Arc;

    let (d1, q1) = open_test_device().expect("noop device");
    let weak_inner = Arc::downgrade(&d1.inner);
    let shaders = Arc::clone(&d1.inner.counters.shader_modules);
    let samplers = Arc::clone(&d1.inner.counters.samplers);
    let bgls = Arc::clone(&d1.inner.counters.bind_group_layouts);
    let pls = Arc::clone(&d1.inner.counters.pipeline_layouts);
    let pipes = Arc::clone(&d1.inner.counters.render_pipelines);
    let live = || {
        (
            shaders.load(Ordering::Relaxed),
            samplers.load(Ordering::Relaxed),
            bgls.load(Ordering::Relaxed),
            pls.load(Ordering::Relaxed),
            pipes.load(Ordering::Relaxed),
        )
    };

    assert_eq!(live(), (0, 0, 0, 0, 0));
    let mut gen_a = MipmapGenerator::new(&d1);
    let mut gen_b = MipmapGenerator::new(&d1);
    assert_eq!(live(), (0, 0, 0, 0, 0));

    let tex_rgba = make_srgb_tex(&d1, TextureFormat::Rgba8UnormSrgb);
    let tex_bgra = make_srgb_tex(&d1, TextureFormat::Bgra8UnormSrgb);
    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(gen_a.generate(&mut enc, &tex_rgba), Ok(()));
        assert_eq!(live(), (1, 1, 1, 1, 1));
        assert_eq!(gen_b.generate(&mut enc, &tex_rgba), Ok(()));
        assert_eq!(live(), (1, 1, 1, 1, 1));
        assert_eq!(generate_mipmaps(&d1, &mut enc, &tex_rgba), Ok(()));
        assert_eq!(live(), (1, 1, 1, 1, 1));
    }
    drop((gen_a, gen_b));
    assert_eq!(live(), (1, 1, 1, 1, 1));

    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(generate_mipmaps(&d1, &mut enc, &tex_bgra), Ok(()));
    }
    assert_eq!(live(), (1, 1, 1, 1, 2));

    // Dropping `NoopDevice` releases all cached resources immediately even while `NoopQueue` lives.
    drop((tex_rgba, tex_bgra, d1));
    assert_eq!(live(), (0, 0, 0, 0, 0));
    drop(q1);
    assert!(weak_inner.upgrade().is_none());
}

#[cfg(all(feature = "test-gpu-noop", not(target_arch = "wasm32")))]
#[test]
fn noop_lost_device_does_not_retain_new_cache_entry() {
    use core::sync::atomic::Ordering;

    let (d1, _q1) = open_test_device().expect("noop device");
    let tex = make_srgb_tex(&d1, TextureFormat::Rgba8UnormSrgb);
    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(generate_mipmaps(&d1, &mut enc, &tex), Ok(()));
    }
    assert_eq!(d1.inner.counters.render_pipelines.load(Ordering::Relaxed), 1);

    d1.destroy();
    assert!(d1.mipmap_cache().cache_id().is_none());
    assert_eq!(d1.inner.counters.render_pipelines.load(Ordering::Relaxed), 0);

    d1.poll(crate::PollType::Poll).ok();
    assert!(d1.is_lost());
    {
        let mut enc = d1.create_command_encoder(&CommandEncoderDescriptor::default());
        assert_eq!(generate_mipmaps(&d1, &mut enc, &tex), Ok(()));
    }
    assert!(d1.mipmap_cache().cache_id().is_none());
    assert_eq!(d1.inner.counters.render_pipelines.load(Ordering::Relaxed), 0);
}

use super::{SHADER_CACHE_ACTIVE_RETENTION, ShaderCachePurge, ShaderEffect, ShaderEvent};
use std::time::Duration;

#[test]
fn active_trim_waits_for_the_last_compilation_and_purges_once() {
    assert_eq!(SHADER_CACHE_ACTIVE_RETENTION, Duration::from_secs(5));
    let mut purge = ShaderCachePurge::default();
    let base = rune_core::time::now();
    let at = |ms| base + Duration::from_millis(ms);
    use ShaderEffect::{DropLocal, Keep, Purge};
    use ShaderEvent::{ActiveTrim, Compiled, Release};
    assert_eq!(purge.step(ActiveTrim(base)), DropLocal);
    assert_eq!(purge.step(Compiled(base)), Keep);
    assert_eq!(purge.step(ActiveTrim(at(4_999))), Keep);
    assert_eq!(purge.step(Compiled(at(5_000))), Keep);
    assert_eq!(purge.step(ActiveTrim(at(9_999))), Keep);
    assert_eq!(purge.step(ActiveTrim(at(10_000))), Purge);
    assert_eq!(purge, ShaderCachePurge::Clean);
    assert_eq!(purge.step(ActiveTrim(at(15_000))), DropLocal);

    assert_eq!(purge.step(Compiled(at(16_000))), Keep);
    assert_eq!(purge.step(Release), Purge);
    assert_eq!(purge.step(ActiveTrim(at(25_000))), DropLocal);
}

#[cfg(target_os = "windows")]
#[test]
fn dx12_trim_skips_in_flight_builds_and_excludes_new_ones_until_clear() {
    use super::{DeviceId, DevicePipelineCache};
    let cache = DevicePipelineCache::new(Some(DeviceId::Hal(1)));
    let base = rune_core::time::now();
    let at = |secs| base + Duration::from_secs(secs);
    let compiled = |time| {
        cache.write(|s| s.shader_purge.step(ShaderEvent::Compiled(time)));
    };
    compiled(base);
    let building = cache.shader_builds.read().unwrap();
    cache.trim_shader_modules(at(5), |_| panic!("must not purge during a build"));
    compiled(at(6));
    drop(building);
    cache.trim_shader_modules(at(10), |effect| assert_eq!(effect, ShaderEffect::Keep));
    let mut cleared = false;
    cache.trim_shader_modules(at(11), |effect| {
        assert_eq!(effect, ShaderEffect::Purge);
        assert!(cache.shader_builds.try_read().is_err());
        cleared = true;
    });
    assert!(cleared && cache.shader_builds.try_read().is_ok());
}

fn test_device_id(n: usize) -> super::DeviceId {
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::DeviceId::Hal(n)
    }
    #[cfg(target_arch = "wasm32")]
    {
        super::DeviceId::WebGpu(n as u64)
    }
}

#[test]
fn wgpu_cpu_gauge_tracks_device_lifecycle_entries_and_eviction_without_drift() {
    use super::{DevicePipelineCache, ElementShaderPipelineKey, Store};
    use std::sync::Arc;

    assert_eq!(rune_gpu::WGPU_CPU_GAUGE.name(), "rune.gpu.wgpu_cpu");
    assert_eq!(rune_gpu::WGPU_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
    assert_eq!(Store::default().wgpu_cpu_bytes(false), 0);
    assert_eq!(Store::default().wgpu_cpu_bytes(true), rune_gpu::WGPU_CPU_DEVICE_BYTES);

    let dummy = DevicePipelineCache::new(None);
    assert_eq!(dummy.wgpu_cpu_leased_bytes(), 0);
    drop(dummy);

    let cache_a = DevicePipelineCache::new(Some(test_device_id(0xA1)));
    let cache_b = DevicePipelineCache::new(Some(test_device_id(0xB2)));
    if procwatch::gauges_enabled() {
        assert_eq!(cache_a.wgpu_cpu_leased_bytes(), rune_gpu::WGPU_CPU_DEVICE_BYTES);
        assert_eq!(cache_b.wgpu_cpu_leased_bytes(), rune_gpu::WGPU_CPU_DEVICE_BYTES);
        assert!(
            rune_gpu::WGPU_CPU_GAUGE.get()
                >= (cache_a.wgpu_cpu_leased_bytes() + cache_b.wgpu_cpu_leased_bytes()) as i64
        );
    }

    // Populating failed element-shader LRU entries and watchers grows the leased container bytes.
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));
    for i in 0..8u64 {
        cache_a.put_element_shader_failed(ElementShaderPipelineKey {
            content_hash: i + 1,
            format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        });
    }
    cache_a.sync_element_shader_watchers(
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        &[101, 102, 103, 104],
        &wake,
    );
    let grown_a = cache_a.wgpu_cpu_leased_bytes();
    if procwatch::gauges_enabled() {
        assert!(
            grown_a > rune_gpu::WGPU_CPU_DEVICE_BYTES,
            "cache mutations must grow rune.gpu.wgpu_cpu lease (got {grown_a})",
        );
        assert!(
            rune_gpu::WGPU_CPU_GAUGE.get()
                >= (grown_a + cache_b.wgpu_cpu_leased_bytes()) as i64
        );
    }

    // Evicting releases cache_a's lease back to 0 without affecting cache_b, and repeat evict is
    // idempotent.
    cache_a.evict();
    assert_eq!(cache_a.wgpu_cpu_leased_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert!(rune_gpu::WGPU_CPU_GAUGE.get() >= cache_b.wgpu_cpu_leased_bytes() as i64);
    }
    cache_a.evict();
    assert_eq!(cache_a.wgpu_cpu_leased_bytes(), 0);

    // Dropping cache_b directly (without evict) also releases its lease cleanly with no underflow.
    drop(cache_b);
    drop(cache_a);
    assert!(rune_gpu::WGPU_CPU_GAUGE.get() >= 0, "rune.gpu.wgpu_cpu must never underflow");
}

#[cfg(not(target_arch = "wasm32"))]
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
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shader_purge_decrements_wgpu_cpu_gauge_by_purged_shader_modules() {
    use super::DevicePipelineCache;
    use crate::dxbc;

    let Some((device, _queue)) = test_device_and_queue() else {
        return;
    };
    let wgsl = "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); } \
                @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
    let lcd_mod = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("wgpu_cpu_purge_test_lcd"),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let csd_mod = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("wgpu_cpu_purge_test_csd"),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    });

    let cache = DevicePipelineCache::new(Some(test_device_id(0xC3)));
    let baseline = cache.wgpu_cpu_leased_bytes();
    cache.put_lcd_shader(false, dxbc::Shaders::one(lcd_mod));
    cache.put_csd_corners_shader(dxbc::TrackedShader::untracked(csd_mod));

    let with_shaders = cache.wgpu_cpu_leased_bytes();
    let expected_delta = 2 * rune_gpu::WGPU_CPU_SHADER_MODULE_BYTES;
    if procwatch::gauges_enabled() {
        assert!(
            with_shaders >= baseline + expected_delta,
            "caching 2 distinct shader modules must add at least {expected_delta} B (before {baseline}, after {with_shaders})",
        );
    }

    cache.drop_shader_modules();
    let after_purge = cache.wgpu_cpu_leased_bytes();
    if procwatch::gauges_enabled() {
        assert_eq!(
            with_shaders - after_purge,
            expected_delta,
            "drop_shader_modules must release exactly the purged shader-module bytes",
        );
    }
    drop(cache);
    assert!(rune_gpu::WGPU_CPU_GAUGE.get() >= 0, "rune.gpu.wgpu_cpu must never underflow");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shader_release_drops_cached_uber_shader_immediately_and_keeps_layouts() {
    use super::{CachedUber, DevicePipelineCache, ShaderEffect, UberKey};
    use crate::{dxbc, variant};

    let Some((device, _queue)) = test_device_and_queue() else {
        return;
    };
    let wgsl = "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); } \
                @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
    let uber_mod = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("uber_release_test"),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    });
    let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("uber_release_bgl"),
        entries: &[],
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("uber_release_pl"),
        bind_group_layouts: &[Some(&bind_layout)],
        immediate_size: 0,
    });
    let cache = DevicePipelineCache::new(Some(test_device_id(0xC4)));
    let key = UberKey::Windfoil { precompiled: true };
    cache.put_uber(
        key,
        CachedUber {
            bind_layout,
            layout,
            shader: Some(dxbc::Shaders::one(uber_mod)),
            source: variant::Source::Precompiled,
        },
    );
    assert!(cache.get_uber(key).unwrap().shader.is_some());

    // Active trim within the 5 s cooldown keeps CachedUber.shader warm.
    let mut effect = None;
    cache.trim_shader_modules(rune_core::time::now(), |e| effect = Some(e));
    assert_eq!(effect, Some(ShaderEffect::Keep));
    assert!(cache.get_uber(key).unwrap().shader.is_some());

    // Idle give_back(false) -> drop_shader_modules() (ShaderEvent::Release) drops CachedUber.shader
    // immediately while preserving CachedUber layouts.
    cache.drop_shader_modules();
    let after = cache.get_uber(key).expect("CachedUber entry must stay cached");
    assert!(after.shader.is_none(), "ShaderEvent::Release must drop CachedUber.shader");
}

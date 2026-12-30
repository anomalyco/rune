//! Shared compile-time and runtime facade parity tests exercising the exact `exports` contract
//! across every active direct backend (`noop`, `vulkan`, `dx12`, `metal`) identically.

macro_rules! facade_parity_suite {
    ($mod_name:ident, $exports:path, $make_instance:expr) => {
        mod $mod_name {
            use core::sync::atomic::{AtomicBool, Ordering};
            use std::sync::Arc;

            use $exports as api;
            use crate::types::{
                BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor,
                ErrorFilter, Extent3d, MapMode, PollType, RequestAdapterOptions, TextureDimension,
                TextureFormat, TextureUsages, TextureViewDescriptor,
            };

            #[test]
            fn facade_contract_bind_group_forget_lifetime_lifo_and_remap() {
                let instance: api::Instance = $make_instance;
                let Ok(adapter) = rune_core::task::block_on(
                    instance.request_adapter(&RequestAdapterOptions::default()),
                ) else {
                    return;
                };
                let Ok((device, queue)) =
                    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
                else {
                    return;
                };

                // 1. Bind group ergonomics (`&bg` and `None`) + `forget_lifetime()`.
                let bgl = device.create_bind_group_layout(&api::BindGroupLayoutDescriptor {
                    label: Some("parity_bgl"),
                    entries: &[],
                });
                let bg = device.create_bind_group(&api::BindGroupDescriptor {
                    label: Some("parity_bg"),
                    layout: &bgl,
                    entries: &[],
                });
                let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
                {
                    let mut cp: api::ComputePass<'static> = enc
                        .begin_compute_pass(&api::ComputePassDescriptor::default())
                        .forget_lifetime();
                    cp.set_bind_group(0, &bg, &[]);
                    cp.set_bind_group(0, None, &[]);
                }
                let _ = queue.submit([enc.finish()]);

                // 2. LIFO error scopes (`ErrorScopeGuard`).
                let outer = device.push_error_scope(ErrorFilter::OutOfMemory);
                let inner = device.push_error_scope(ErrorFilter::Validation);
                assert!(rune_core::task::block_on(inner.pop()).is_none());
                assert!(rune_core::task::block_on(outer.pop()).is_none());

                // 3. Buffer map -> unmap -> remap roundtrip.
                let buf = device.create_buffer(&BufferDescriptor {
                    label: Some("parity_buf"),
                    size: 16,
                    usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let ok1 = Arc::new(AtomicBool::new(false));
                let ok1_c = Arc::clone(&ok1);
                buf.slice(..).map_async(MapMode::Read, move |r| {
                    ok1_c.store(r.is_ok(), Ordering::SeqCst);
                });
                device.poll(PollType::wait_indefinitely()).ok();
                device.poll(PollType::Poll).ok();
                assert!(ok1.load(Ordering::SeqCst));
                buf.unmap();

                let ok2 = Arc::new(AtomicBool::new(false));
                let ok2_c = Arc::clone(&ok2);
                buf.slice(..).map_async(MapMode::Read, move |r| {
                    ok2_c.store(r.is_ok(), Ordering::SeqCst);
                });
                device.poll(PollType::wait_indefinitely()).ok();
                device.poll(PollType::Poll).ok();
                assert!(ok2.load(Ordering::SeqCst));
                buf.unmap();
            }

            #[test]
            fn facade_contract_record_while_mapped_unmap_then_submit_roundtrip() {
                let instance: api::Instance = $make_instance;
                let Ok(adapter) = rune_core::task::block_on(
                    instance.request_adapter(&RequestAdapterOptions::default()),
                ) else {
                    return;
                };
                let Ok((device, queue)) =
                    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
                else {
                    return;
                };

                let payload: [u8; 16] = [
                    0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87,
                    0x98, 0xa9, 0xba, 0xcb, 0xdc, 0xed, 0xfe, 0x0f,
                ];
                let src = device.create_buffer(&BufferDescriptor {
                    label: Some("parity_mapped_src"),
                    size: payload.len() as u64,
                    usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                });
                let dst = device.create_buffer(&BufferDescriptor {
                    label: Some("parity_readback_dst"),
                    size: payload.len() as u64,
                    usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });

                let scope = device.push_error_scope(ErrorFilter::Validation);
                let mut view = src
                    .slice(..)
                    .get_mapped_range_mut()
                    .expect("mapped_at_creation src must be writable");
                let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
                enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(payload.len() as u64));
                view.copy_from_slice(&payload);
                drop(view);
                src.unmap();

                let _ = queue.submit([enc.finish()]);
                let mapped = Arc::new(AtomicBool::new(false));
                let mapped_c = Arc::clone(&mapped);
                dst.slice(..).map_async(MapMode::Read, move |res| {
                    mapped_c.store(res.is_ok(), Ordering::SeqCst);
                });
                device.poll(PollType::wait_indefinitely()).ok();
                device.poll(PollType::Poll).ok();
                assert!(mapped.load(Ordering::SeqCst), "readback map_async must succeed");
                {
                    let out = dst.slice(..).get_mapped_range().expect("mapped readback");
                    assert_eq!(&*out, &payload);
                }
                dst.unmap();
                assert!(
                    rune_core::task::block_on(scope.pop()).is_none(),
                    "record-while-mapped -> unmap -> submit must not emit a validation error"
                );
            }

            #[test]
            fn facade_contract_copy_only_texture_view_reports_no_validation_error() {
                let instance: api::Instance = $make_instance;
                let Ok(adapter) = rune_core::task::block_on(
                    instance.request_adapter(&RequestAdapterOptions::default()),
                ) else {
                    return;
                };
                let Ok((device, _queue)) =
                    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
                else {
                    return;
                };

                let scope = device.push_error_scope(ErrorFilter::Validation);
                let copy_only = device.create_texture(&api::TextureDescriptor {
                    label: Some("parity_copy_only"),
                    size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Rgba8Unorm,
                    usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let _default_view = copy_only.create_view(&TextureViewDescriptor::default());
                let _narrow_view = copy_only.create_view(&TextureViewDescriptor {
                    usage: Some(TextureUsages::COPY_SRC),
                    ..Default::default()
                });

                let sampled_copy = device.create_texture(&api::TextureDescriptor {
                    label: Some("parity_sampled_copy"),
                    size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Rgba8Unorm,
                    usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let _copy_override = sampled_copy.create_view(&TextureViewDescriptor {
                    usage: Some(TextureUsages::COPY_SRC),
                    ..Default::default()
                });
                let _sampled_override = sampled_copy.create_view(&TextureViewDescriptor {
                    usage: Some(TextureUsages::TEXTURE_BINDING),
                    ..Default::default()
                });
                assert!(
                    rune_core::task::block_on(scope.pop()).is_none(),
                    "copy-only texture views must not emit a validation error"
                );
            }

            #[test]
            #[forbid(unsafe_code)]
            fn facade_contract_create_empty_pipeline_cache_is_safe() {
                let _ctor: fn(&api::Device, crate::types::Label<'_>) -> api::PipelineCache =
                    api::Device::create_empty_pipeline_cache;

                let instance: api::Instance = $make_instance;
                let Ok(adapter) = rune_core::task::block_on(
                    instance.request_adapter(&RequestAdapterOptions::default()),
                ) else {
                    return;
                };
                let Ok((device, _queue)) =
                    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
                else {
                    return;
                };

                let scope = device.push_error_scope(ErrorFilter::Validation);
                let named = device.create_empty_pipeline_cache(Some("parity_empty_cache"));
                let unnamed = device.create_empty_pipeline_cache(None);
                let _named_data: Option<Vec<u8>> = named.get_data();
                let _unnamed_data: Option<Vec<u8>> = unnamed.get_data();
                assert!(
                    rune_core::task::block_on(scope.pop()).is_none(),
                    "create_empty_pipeline_cache must not emit a validation error"
                );
            }
        }
    };
}

facade_parity_suite!(noop_parity, crate::noop::exports, {
    let mut desc = crate::types::InstanceDescriptor::new_without_display_handle();
    desc.backends = crate::types::Backends::NOOP;
    desc.backend_options.noop.enable = true;
    crate::noop::exports::Instance::new(desc)
});

#[cfg(any(target_os = "linux", target_os = "android"))]
facade_parity_suite!(
    vulkan_parity,
    crate::vulkan::exports,
    crate::vulkan::exports::Instance::new(
        crate::types::InstanceDescriptor::new_without_display_handle()
    )
);

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
facade_parity_suite!(
    dx12_parity,
    crate::dx12::exports,
    crate::dx12::exports::Instance::new(
        crate::types::InstanceDescriptor::new_without_display_handle()
    )
);

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
facade_parity_suite!(
    metal_parity,
    crate::metal::exports,
    crate::metal::exports::Instance::new(
        crate::types::InstanceDescriptor::new_without_display_handle()
    )
);

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn vulkan_and_noop_device_interop_queries_preserve_contract() {
    use crate::types::{DeviceDescriptor, InstanceDescriptor, PollType, RequestAdapterOptions};
    use crate::vulkan::vk_ffi as vk;

    let mut noop_desc = InstanceDescriptor::new_without_display_handle();
    noop_desc.backends = crate::types::Backends::NOOP;
    noop_desc.backend_options.noop.enable = true;
    let noop_instance = crate::noop::exports::Instance::new(noop_desc);
    let noop_adapter = rune_core::task::block_on(
        noop_instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .expect("noop adapter");
    let (noop_device, _noop_queue) =
        rune_core::task::block_on(noop_adapter.request_device(&DeviceDescriptor::default()))
            .expect("noop device");
    assert!(noop_device.try_raw_vk_get_instance_proc_addr().is_none());
    assert_eq!(noop_device.raw_vk_device_api_version(), 0);
    assert!(!noop_device.uses_timeline_semaphore());
    assert!(!noop_device.is_hardware_lost());
    assert!(!noop_device.has_external_fence_fd());
    noop_device.destroy();
    noop_device.poll(PollType::Poll).expect("poll noop destroy");
    assert!(noop_device.is_lost());
    assert!(!noop_device.is_hardware_lost());

    let vk_instance = crate::vulkan::exports::Instance::new(
        InstanceDescriptor::new_without_display_handle(),
    );
    let Ok(vk_adapter) = rune_core::task::block_on(
        vk_instance.request_adapter(&RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let Ok((vk_device, _vk_queue)) =
        rune_core::task::block_on(vk_adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };
    let gipa: vk::PFN_vkGetInstanceProcAddr = vk_device.raw_vk_get_instance_proc_addr();
    let try_gipa = vk_device
        .try_raw_vk_get_instance_proc_addr()
        .expect("vulkan device exposes vkGetInstanceProcAddr");
    assert!(core::ptr::fn_addr_eq(gipa, try_gipa));
    assert!(core::ptr::fn_addr_eq(
        gipa,
        vk_device.0.shared.instance.entry.get_instance_proc_addr(),
    ));
    assert_eq!(
        vk_device.raw_vk_device_api_version(),
        vk_device.0.physical_properties().api_version,
    );
    assert!(vk_device.raw_vk_device_api_version() >= vk::API_VERSION_1_0);
    assert_eq!(vk_device.uses_timeline_semaphore(), vk_device.0.uses_timeline_semaphore());
    let expected_fence_fd = vk_adapter.0.device_api_version >= vk::API_VERSION_1_1
        && vk_adapter.0.supports_extension(vk::KHR_EXTERNAL_FENCE_FD_NAME);
    assert_eq!(vk_device.has_external_fence_fd(), expected_fence_fd);
    assert!(!vk_device.is_lost());
    assert!(!vk_device.is_hardware_lost());
    vk_device.destroy();
    vk_device.poll(PollType::Poll).expect("poll vulkan destroy");
    assert!(vk_device.is_lost());
    assert!(!vk_device.is_hardware_lost());
    vk_device.0.shared.mark_hardware_lost_locked();
    assert!(vk_device.is_hardware_lost());
}
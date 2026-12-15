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
                ErrorFilter, MapMode, PollType, RequestAdapterOptions,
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

#[cfg(target_os = "windows")]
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
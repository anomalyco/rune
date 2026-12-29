//! Tests for external Vulkan instance/device creation callbacks, keep-alive lifetime, physical
//! device wrapping, and serialized `VkQueue` access.

use core::ffi::c_void;
use core::mem;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::types::{
    Backends, BufferDescriptor, BufferUsages, DeviceDescriptor, Extent3d, InstanceDescriptor,
    RequestAdapterOptions, TextureDimension, TextureFormat, TextureUsages,
};

use super::super::vk_ffi as vk;
use super::{Instance, TextureDescriptor, VkCreateInstanceError};

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn new_with_vk_create_rejects_disabled_backend_and_invalid_api_version() {
    let dropped = Arc::new(AtomicBool::new(false));
    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.backends = Backends::empty();
    let mut called = false;
    // SAFETY: callback is never invoked when `Backends::VULKAN` is absent.
    let err = unsafe {
        Instance::new_with_vk_create(
            desc,
            vk::API_VERSION_1_3,
            Some(Box::new(DropFlag(Arc::clone(&dropped)))),
            |_, _| {
                called = true;
                Err(vk::Result::ERROR_INITIALIZATION_FAILED)
            },
        )
    }
    .expect_err("disabled backend must fail");
    assert!(!called);
    assert!(dropped.load(Ordering::SeqCst));
    assert!(matches!(err, VkCreateInstanceError::Unavailable(_)));

    let dropped2 = Arc::new(AtomicBool::new(false));
    let mut called2 = false;
    // SAFETY: callback is never invoked when `max_api_version < 1.0`.
    let err2 = unsafe {
        Instance::new_with_vk_create(
            InstanceDescriptor::new_without_display_handle(),
            0,
            Some(Box::new(DropFlag(Arc::clone(&dropped2)))),
            |_, _| {
                called2 = true;
                Err(vk::Result::ERROR_INITIALIZATION_FAILED)
            },
        )
    }
    .expect_err("version below 1.0 must fail");
    assert!(!called2);
    assert!(dropped2.load(Ordering::SeqCst));
    assert_eq!(err2, VkCreateInstanceError::InvalidApiVersion(0));

    let mut disabled_desc = InstanceDescriptor::new_without_display_handle();
    disabled_desc.backends = Backends::empty();
    let disabled = Instance::new(disabled_desc);
    assert!(disabled.try_raw_vk_instance().is_none());
    assert!(disabled.try_raw_vk_get_instance_proc_addr().is_none());
    // SAFETY: null handle is explicitly accepted and returns `None`.
    assert!(unsafe { disabled.adapter_from_vk_physical_device(vk::PhysicalDevice::null()) }.is_none());
}

#[test]
fn noop_interop_stubs_return_unavailable_without_invoking_callbacks() {
    use crate::noop::NoopInstance;

    let mut called = false;
    // SAFETY: noop stub never invokes the callback.
    let res = unsafe {
        NoopInstance::new_with_vk_create(
            InstanceDescriptor::new_without_display_handle(),
            vk::API_VERSION_1_3,
            None,
            |_, _| {
                called = true;
                Err(vk::Result::ERROR_INITIALIZATION_FAILED)
            },
        )
    };
    assert!(!called);
    assert!(matches!(res, Err(VkCreateInstanceError::Unavailable(_))));

    let mut noop_desc = InstanceDescriptor::new_without_display_handle();
    noop_desc.backends = Backends::NOOP;
    noop_desc.backend_options.noop.enable = true;
    let inst = NoopInstance::new(noop_desc);
    assert!(inst.try_raw_vk_instance().is_none());
    assert!(inst.try_raw_vk_get_instance_proc_addr().is_none());
    // SAFETY: noop stub ignores the handle and returns `None`.
    assert!(unsafe { inst.adapter_from_vk_physical_device(vk::PhysicalDevice::null()) }.is_none());

    let adapter = rune_core::task::block_on(inst.request_adapter(&RequestAdapterOptions::default()))
        .expect("noop adapter");
    assert!(adapter.try_raw_physical_device().is_none());
    // SAFETY: noop stub never invokes the callback.
    let dev_err = unsafe {
        adapter.request_device_with_vk_create(&DeviceDescriptor::default(), |_, _, _| {
            called = true;
            Err(vk::Result::ERROR_INITIALIZATION_FAILED)
        })
    };
    assert!(!called);
    assert!(dev_err.is_err());

    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
        .expect("noop device");
    assert!(!device.is_externally_created_vk_device());
    // SAFETY: noop stub never invokes the callback.
    let locked = unsafe { queue.with_vk_queue_locked(|_| 42u32) };
    assert_eq!(locked, None);
}

#[test]
fn external_create_error_and_round_trip_with_keep_alive() {
    type PfnCreateInstance = unsafe extern "system" fn(
        *const vk::InstanceCreateInfo,
        *const c_void,
        *mut vk::InstanceHandle,
    ) -> vk::Result;
    type PfnCreateDevice = unsafe extern "system" fn(
        vk::PhysicalDevice,
        *const vk::DeviceCreateInfo,
        *const c_void,
        *mut vk::DeviceHandle,
    ) -> vk::Result;

    // 1. Callback error returns cleanly and drops keep-alive (skip if `libvulkan` is absent).
    let err_dropped = Arc::new(AtomicBool::new(false));
    let mut err_cb_called = false;
    // SAFETY: callback returns an error without creating a `VkInstance`.
    let err = unsafe {
        Instance::new_with_vk_create(
            InstanceDescriptor::new_without_display_handle(),
            vk::API_VERSION_1_1,
            Some(Box::new(DropFlag(Arc::clone(&err_dropped)))),
            |_, info| {
                err_cb_called = true;
                assert!(!info.p_application_info.is_null());
                // SAFETY: `p_application_info` points to Rune's live stack `ApplicationInfo`.
                let ver = (*info.p_application_info).api_version;
                assert!((vk::API_VERSION_1_0..=vk::API_VERSION_1_1).contains(&ver));
                Err(vk::Result::ERROR_INITIALIZATION_FAILED)
            },
        )
    }
    .expect_err("callback error must propagate");
    assert!(err_dropped.load(Ordering::SeqCst));
    if !err_cb_called {
        eprintln!("skipping live Vulkan external-create test (no loader): {err}");
        return;
    }
    assert!(matches!(
        err,
        VkCreateInstanceError::Vulkan { code: Some(vk::Result::ERROR_INITIALIZATION_FAILED), .. }
    ));

    // 2. Full round-trip through `vkCreateInstance` and `vkCreateDevice` resolved via `gipa`.
    let keep_dropped = Arc::new(AtomicBool::new(false));
    let mut created_inst = vk::InstanceHandle::null();
    // SAFETY: delegates directly to the loader's `vkCreateInstance` with a NULL allocator.
    let instance = match unsafe {
        Instance::new_with_vk_create(
            InstanceDescriptor::new_without_display_handle(),
            vk::API_VERSION_1_3,
            Some(Box::new(DropFlag(Arc::clone(&keep_dropped)))),
            |gipa, info| {
                let Some(sym) = gipa(vk::InstanceHandle::null(), c"vkCreateInstance".as_ptr()) else {
                    return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
                };
                let create_fn: PfnCreateInstance =
                    mem::transmute::<unsafe extern "system" fn(), PfnCreateInstance>(sym);
                let mut handle = vk::InstanceHandle::null();
                let res = create_fn(info, ptr::null(), &mut handle);
                if res == vk::Result::SUCCESS {
                    created_inst = handle;
                    Ok(handle)
                } else {
                    Err(res)
                }
            },
        )
    } {
        Ok(inst) => inst,
        Err(e) => {
            assert!(keep_dropped.load(Ordering::SeqCst));
            eprintln!("skipping live Vulkan external-create test (no ICD): {e}");
            return;
        }
    };
    assert_eq!(instance.try_raw_vk_instance().map(vk::Instance::handle), Some(created_inst));
    assert!(instance.try_raw_vk_get_instance_proc_addr().is_some());
    // SAFETY: null handle is explicitly accepted and returns `None`.
    assert!(unsafe { instance.adapter_from_vk_physical_device(vk::PhysicalDevice::null()) }.is_none());

    let Ok(enumerated) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        drop(instance);
        assert!(keep_dropped.load(Ordering::SeqCst));
        return;
    };
    let phd = enumerated.try_raw_physical_device().expect("raw physical device");
    // SAFETY: `phd` was enumerated from `instance`.
    let wrapped = unsafe { instance.adapter_from_vk_physical_device(phd) }
        .expect("adapter_from_vk_physical_device must match enumerated adapter");
    assert_eq!(wrapped.features(), enumerated.features());
    assert_eq!(wrapped.limits(), enumerated.limits());

    // Normal `request_device` is not marked externally created.
    let (normal_dev, normal_q) =
        rune_core::task::block_on(enumerated.request_device(&DeviceDescriptor::default()))
            .expect("normal request_device");
    assert!(!normal_dev.is_externally_created_vk_device());
    drop((normal_dev, normal_q, enumerated));

    // Device-creation callback error propagates cleanly.
    // SAFETY: callback returns an error without creating a `VkDevice`.
    let dev_err = unsafe {
        wrapped.request_device_with_vk_create(&DeviceDescriptor::default(), |_, _, _| {
            Err(vk::Result::ERROR_FEATURE_NOT_PRESENT)
        })
    };
    assert!(dev_err.is_err());

    let inst_handle = created_inst;
    // SAFETY: delegates directly to `vkCreateDevice` resolved from `inst_handle` with NULL allocator.
    let (device, queue) = unsafe {
        wrapped.request_device_with_vk_create(&DeviceDescriptor::default(), |gipa, p, info| {
            let Some(sym) = gipa(inst_handle, c"vkCreateDevice".as_ptr()) else {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            };
            let create_fn: PfnCreateDevice =
                mem::transmute::<unsafe extern "system" fn(), PfnCreateDevice>(sym);
            let mut dev = vk::DeviceHandle::null();
            let res = create_fn(p, info, ptr::null(), &mut dev);
            if res == vk::Result::SUCCESS { Ok(dev) } else { Err(res) }
        })
    }
    .expect("request_device_with_vk_create");
    assert!(device.is_externally_created_vk_device());

    // `with_vk_queue_locked` holds `queue_lock` for the duration of the closure.
    let shared = Arc::clone(&device.0.shared);
    // SAFETY: closure only inspects the handle and `try_lock` without re-entering Rune.
    let non_null = unsafe {
        queue.with_vk_queue_locked(|q| {
            assert!(shared.queue_lock.try_lock().is_err(), "queue_lock must be held");
            !q.is_null()
        })
    };
    assert_eq!(non_null, Some(true));
    assert!(shared.queue_lock.try_lock().is_ok(), "queue_lock must be released");
    drop(shared);

    // Keep-alive stays alive while a buffer or texture outlives Instance/Adapter/Device/Queue.
    let buffer = device.create_buffer(&BufferDescriptor {
        label: Some("keep-alive-buf"),
        size: 64,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let texture = device.create_texture(&TextureDescriptor {
        label: Some("keep-alive-tex"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });

    drop((instance, wrapped, queue, device));
    assert!(!keep_dropped.load(Ordering::SeqCst), "keep_alive must outlive Device while resources live");
    drop(buffer);
    assert!(!keep_dropped.load(Ordering::SeqCst), "keep_alive must outlive Buffer while Texture lives");
    drop(texture);
    assert!(keep_dropped.load(Ordering::SeqCst), "keep_alive must drop after last Vulkan child");
}

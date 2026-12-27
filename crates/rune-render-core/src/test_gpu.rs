//! Process-wide shared GPU `Instance`, `Adapter`, `Device`, and `Queue` helpers for
//! `rune-render-core` unit tests.
//!
//! Creating and dropping dozens of independent Vulkan instances and devices concurrently across
//! parallel test threads can deadlock or segfault inside the Linux NVIDIA driver (lock-order
//! inversion between `vkCreateInstance` / `vkEnumerateInstanceExtensionProperties` and
//! `vkDestroyDevice` / thread-local teardown). Keeping the test instances and devices alive in
//! `OnceLock` statics and serializing adapter/device creation behind `INIT_LOCK` avoids both
//! concurrent instance enumeration and mid-run `vkDestroyDevice`.

use std::sync::{Mutex, OnceLock};

type GpuTriple = (rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue);

/// Serializes `Instance::new`, `request_adapter`, `pick::pick`, and `request_device` calls.
///
/// Lock-order invariant: always resolve `shared_instance()` / `shared_picked_instance()` *before*
/// locking `INIT_LOCK` so `OnceLock::get_or_init` never re-enters `INIT_LOCK` on the same thread.
/// `FEATURE_DEVICES` and `OPTIONAL_FEATURE_DEVICES` may lock `INIT_LOCK` while held, never the
/// reverse.
static INIT_LOCK: Mutex<()> = Mutex::new(());

fn shared_instance() -> &'static rune_gpu::Instance {
    static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
        rune_gpu::Instance::new(desc)
    })
}

fn shared_picked_instance() -> &'static rune_gpu::Instance {
    #[cfg(target_os = "windows")]
    {
        static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
        INSTANCE.get_or_init(|| {
            let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = rune_gpu::Backends::DX12;
            desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
            rune_gpu::Instance::new(desc)
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        shared_instance()
    }
}

/// Shared default real (non-`Noop`) adapter, device, and queue, kept alive for the process.
pub(crate) fn real_adapter_device_and_queue() -> Option<GpuTriple> {
    static REAL: OnceLock<Option<GpuTriple>> = OnceLock::new();
    REAL.get_or_init(|| {
        let instance = shared_instance();
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        if adapter.get_info().backend == rune_gpu::Backend::Noop {
            return None;
        }
        let (device, queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
                .ok()?;
        Some((adapter, device, queue))
    })
    .clone()
}

pub(crate) fn real_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    real_adapter_device_and_queue().map(|(_, d, q)| (d, q))
}

pub(crate) fn real_device() -> Option<rune_gpu::Device> {
    real_adapter_device_and_queue().map(|(_, d, _)| d)
}

#[cfg(feature = "test-gpu-noop")]
fn noop_adapter_device_and_queue() -> Option<GpuTriple> {
    static NOOP: OnceLock<Option<(rune_gpu::Instance, GpuTriple)>> = OnceLock::new();
    NOOP.get_or_init(|| {
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        let (device, queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
                .ok()?;
        Some((instance, (adapter, device, queue)))
    })
    .as_ref()
    .map(|(_, triple)| triple.clone())
}

/// Shared default adapter, device, and queue, falling back to the `Noop` backend when
/// `test-gpu-noop` is enabled and no real adapter is available.
pub(crate) fn default_adapter_device_and_queue() -> Option<GpuTriple> {
    if let Some(triple) = real_adapter_device_and_queue() {
        return Some(triple);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        noop_adapter_device_and_queue()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

pub(crate) fn default_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    default_adapter_device_and_queue().map(|(_, d, q)| (d, q))
}

pub(crate) fn default_device() -> Option<rune_gpu::Device> {
    default_adapter_device_and_queue().map(|(_, d, _)| d)
}

/// Prefers the shared `Noop` device when `test-gpu-noop` is enabled, otherwise uses the shared
/// real device.
pub(crate) fn noop_or_real_device() -> Option<rune_gpu::Device> {
    #[cfg(feature = "test-gpu-noop")]
    {
        noop_adapter_device_and_queue().map(|(_, d, _)| d)
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        real_device()
    }
}

/// Shared `rune_gpu::pick::pick` adapter, device, and queue configured with `free_features`,
/// downlevel limits expanded to the adapter's resolution/alignment, and `MemoryHints::MemoryUsage`.
pub(crate) fn picked_adapter_device_and_queue() -> Option<GpuTriple> {
    static PICKED: OnceLock<Result<GpuTriple, String>> = OnceLock::new();
    let res = PICKED.get_or_init(|| {
        let instance = shared_picked_instance();
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pick = rune_gpu::pick::pick(instance, None, false)?;
        let limits = rune_gpu::Limits::downlevel_defaults()
            .using_resolution(pick.adapter.limits())
            .using_alignment(pick.adapter.limits());
        let (device, queue) =
            rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
                label: Some("rune-render-core-shared-test"),
                required_features: rune_gpu::backend::free_features(&pick.adapter),
                required_limits: limits,
                memory_hints: rune_gpu::MemoryHints::MemoryUsage,
                ..Default::default()
            }))
            .expect("request_device failed for shared rune-render-core test GPU");
        Ok((pick.adapter, device, queue))
    });
    match res {
        Ok(triple) => Some(triple.clone()),
        Err(err) => {
            rune_gpu::skip_test_without_gpu(err);
            None
        }
    }
}

pub(crate) fn picked_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    picked_adapter_device_and_queue().map(|(_, d, q)| (d, q))
}

/// Shared device and queue with `required_features` enabled, cached for the process so custom
/// feature devices are never destroyed concurrently with instance/device creation.
pub(crate) fn device_with_features(
    required_features: rune_gpu::Features,
    configure_noop_features: bool,
) -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    if required_features.is_empty() && !configure_noop_features {
        return default_device_and_queue();
    }
    type Entry = (rune_gpu::Features, bool, Option<(rune_gpu::Device, rune_gpu::Queue)>);
    static CACHE: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    let instance = shared_instance();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, cached)) = entries
        .iter()
        .find(|(f, cfg_noop, _)| *f == required_features && *cfg_noop == configure_noop_features)
    {
        return cached.clone();
    }
    let created = {
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let desc = rune_gpu::DeviceDescriptor { required_features, ..Default::default() };
        let real = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()
        .filter(|a| a.features().contains(required_features))
        .and_then(|a| rune_core::task::block_on(a.request_device(&desc)).ok());
        if real.is_some() {
            real
        } else {
            #[cfg(feature = "test-gpu-noop")]
            {
                let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
                descriptor.backends = rune_gpu::Backends::NOOP;
                descriptor.backend_options.noop.enable = true;
                if configure_noop_features {
                    descriptor.backend_options.noop.features = Some(required_features);
                }
                let noop = rune_gpu::Instance::new(descriptor);
                rune_core::task::block_on(
                    noop.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
                )
                .ok()
                .filter(|a| configure_noop_features || a.features().contains(required_features))
                .and_then(|a| rune_core::task::block_on(a.request_device(&desc)).ok())
            }
            #[cfg(not(feature = "test-gpu-noop"))]
            {
                let _ = configure_noop_features;
                None
            }
        }
    };
    entries.push((required_features, configure_noop_features, created.clone()));
    created
}

/// Shared adapter, device, and queue requesting `adapter.features() & optional_mask`, cached for
/// the process.
pub(crate) fn adapter_device_with_optional_features(
    optional_mask: rune_gpu::Features,
) -> Option<GpuTriple> {
    type Entry = (rune_gpu::Features, Option<GpuTriple>);
    static CACHE: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    let instance = shared_instance();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, cached)) = entries.iter().find(|(m, _)| *m == optional_mask) {
        return cached.clone();
    }
    let request = |adapter: rune_gpu::Adapter| {
        let required_features = adapter.features() & optional_mask;
        let desc = rune_gpu::DeviceDescriptor { required_features, ..Default::default() };
        let (device, queue) = rune_core::task::block_on(adapter.request_device(&desc)).ok()?;
        Some((adapter, device, queue))
    };
    let created = {
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let real = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()
        .and_then(request);
        if real.is_some() {
            real
        } else {
            #[cfg(feature = "test-gpu-noop")]
            {
                let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
                descriptor.backends = rune_gpu::Backends::NOOP;
                descriptor.backend_options.noop.enable = true;
                let noop = rune_gpu::Instance::new(descriptor);
                rune_core::task::block_on(
                    noop.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
                )
                .ok()
                .and_then(request)
            }
            #[cfg(not(feature = "test-gpu-noop"))]
            {
                None
            }
        }
    };
    entries.push((optional_mask, created.clone()));
    created
}

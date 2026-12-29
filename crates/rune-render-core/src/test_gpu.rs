//! Process-wide shared GPU `Instance`, `Adapter`, `Device`, and `Queue` helpers for
//! `rune-render-core` unit tests.
//!
//! Creating and dropping dozens of independent Vulkan instances and devices concurrently across
//! parallel test threads can deadlock or segfault inside the Linux NVIDIA driver (lock-order
//! inversion between `vkCreateInstance` / `vkEnumerateInstanceExtensionProperties` and
//! `vkDestroyDevice` / thread-local teardown). Keeping the test instances and devices alive in
//! `OnceLock` statics and serializing adapter/device creation behind `INIT_LOCK` avoids both
//! concurrent instance enumeration and mid-run `vkDestroyDevice` in multi-test processes.
//!
//! Because Rust never drops `static` items on process exit, retaining a `Device` in a `OnceLock`
//! skips `vkQueueWaitIdle` and `vkDestroyDevice`. On Linux Mesa Lavapipe, unpolled submissions
//! can then keep `lvp_queue` / `lp_rast` / LLVM JIT worker threads running while `libc::exit()`
//! destroys `libLLVM` globals, causing a post-exit `SIGSEGV` (#13440). In isolated single-test
//! processes (`NEXTEST_RUN_ID`), helpers therefore return owned, uncached handles so `Device` and
//! `Instance` drop cleanly before `main()` returns; in shared multi-test processes on Linux, the
//! last exiting GPU test thread drains all cached devices before `exit()`.

use std::sync::{Mutex, OnceLock};

type GpuTriple = (rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue);

/// Serializes `Instance::new`, `request_adapter`, `pick::pick`, and `request_device` calls.
///
/// Lock-order invariant: always resolve `shared_instance()` / `shared_picked_instance()` *before*
/// locking `INIT_LOCK` so `OnceLock::get_or_init` never re-enters `INIT_LOCK` on the same thread.
/// Feature-device caches may lock `INIT_LOCK` while held, never the reverse. `CACHED_DEVICES` (on
/// Linux) is a strict leaf lock and is never held across `Device::poll`.
static INIT_LOCK: Mutex<()> = Mutex::new(());

static REAL: OnceLock<Option<GpuTriple>> = OnceLock::new();

/// Returns `true` when each unit test runs in its own process (such as `cargo nextest`), where no
/// sibling test threads can race `vkCreateInstance` against `vkDestroyDevice` (#12015).
fn is_isolated_test_process() -> bool {
    std::env::var_os("NEXTEST_RUN_ID").is_some()
}

#[cfg(target_os = "linux")]
static CACHED_DEVICES: Mutex<Vec<rune_gpu::Device>> = Mutex::new(Vec::new());

#[cfg(target_os = "linux")]
static ACTIVE_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_os = "linux")]
fn register_cached_device(device: &rune_gpu::Device) {
    CACHED_DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(device.clone());
}

#[cfg(not(target_os = "linux"))]
fn register_cached_device(_device: &rune_gpu::Device) {}

/// Drains submitted work on all cached devices when the last active GPU test thread exits in a
/// multi-test Linux process, without calling `vkDestroyDevice` (preserving #12015) or racing an
/// active sibling test's polling assertions.
#[cfg(target_os = "linux")]
fn arm_thread_drain() {
    use std::cell::Cell;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    struct DrainGuard(Cell<bool>);

    impl Drop for DrainGuard {
        fn drop(&mut self) {
            if self.0.get() && ACTIVE_THREADS.fetch_sub(1, Ordering::AcqRel) == 1 {
                let devices = CACHED_DEVICES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                for device in devices {
                    device
                        .poll(rune_gpu::PollType::Wait {
                            submission_index: None,
                            timeout: Some(Duration::from_secs(30)),
                        })
                        .ok();
                }
            }
        }
    }

    rune_core::tls::thread_local! {
        static GUARD: DrainGuard = const { DrainGuard(Cell::new(false)) };
    }

    GUARD
        .try_with(|guard| {
            if !guard.0.replace(true) {
                ACTIVE_THREADS.fetch_add(1, Ordering::AcqRel);
            }
        })
        .ok();
}

#[cfg(not(target_os = "linux"))]
fn arm_thread_drain() {}

fn create_instance() -> rune_gpu::Instance {
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    rune_gpu::Instance::new(desc)
}

fn shared_instance() -> &'static rune_gpu::Instance {
    static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
    INSTANCE.get_or_init(create_instance)
}

fn create_picked_instance() -> rune_gpu::Instance {
    #[cfg(target_os = "windows")]
    {
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = rune_gpu::Backends::DX12;
        desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
        rune_gpu::Instance::new(desc)
    }
    #[cfg(not(target_os = "windows"))]
    {
        create_instance()
    }
}

fn shared_picked_instance() -> &'static rune_gpu::Instance {
    #[cfg(target_os = "windows")]
    {
        static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
        INSTANCE.get_or_init(create_picked_instance)
    }
    #[cfg(not(target_os = "windows"))]
    {
        shared_instance()
    }
}

fn create_real_adapter_device_and_queue(instance: &rune_gpu::Instance) -> Option<GpuTriple> {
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
}

/// Default real (non-`Noop`) adapter, device, and queue; shared for the process in multi-test
/// runs and owned per call in isolated single-test processes.
pub(crate) fn real_adapter_device_and_queue() -> Option<GpuTriple> {
    if is_isolated_test_process() {
        let instance = create_instance();
        return create_real_adapter_device_and_queue(&instance);
    }
    let triple = REAL
        .get_or_init(|| {
            let instance = shared_instance();
            let created = create_real_adapter_device_and_queue(instance);
            if let Some((_, ref device, _)) = created {
                register_cached_device(device);
            }
            created
        })
        .clone();
    if triple.is_some() {
        arm_thread_drain();
    }
    triple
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

fn create_picked_adapter_device_and_queue(
    instance: &rune_gpu::Instance,
) -> Result<GpuTriple, String> {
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
}

/// `rune_gpu::pick::pick` adapter, device, and queue configured with `free_features`, downlevel
/// limits expanded to the adapter's resolution/alignment, and `MemoryHints::MemoryUsage`.
pub(crate) fn picked_adapter_device_and_queue() -> Option<GpuTriple> {
    if is_isolated_test_process() {
        let instance = create_picked_instance();
        return match create_picked_adapter_device_and_queue(&instance) {
            Ok(triple) => Some(triple),
            Err(err) => {
                rune_gpu::skip_test_without_gpu(&err);
                None
            }
        };
    }
    static PICKED: OnceLock<Result<GpuTriple, String>> = OnceLock::new();
    let res = PICKED.get_or_init(|| {
        let instance = shared_picked_instance();
        let created = create_picked_adapter_device_and_queue(instance);
        if let Ok((_, ref device, _)) = created {
            register_cached_device(device);
        }
        created
    });
    match res {
        Ok(triple) => {
            arm_thread_drain();
            Some(triple.clone())
        }
        Err(err) => {
            rune_gpu::skip_test_without_gpu(err);
            None
        }
    }
}

pub(crate) fn picked_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    picked_adapter_device_and_queue().map(|(_, d, q)| (d, q))
}

fn create_device_with_features(
    instance: &rune_gpu::Instance,
    required_features: rune_gpu::Features,
    configure_noop_features: bool,
) -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let desc = rune_gpu::DeviceDescriptor { required_features, ..Default::default() };
    let real = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    )
    .ok()
    .filter(|a| a.features().contains(required_features))
    .and_then(|a| rune_core::task::block_on(a.request_device(&desc)).ok());
    if real.is_some() {
        return real;
    }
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

/// Device and queue with `required_features` enabled; cached for the process in multi-test runs so
/// custom feature devices are never destroyed concurrently with instance/device creation.
pub(crate) fn device_with_features(
    required_features: rune_gpu::Features,
    configure_noop_features: bool,
) -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    if required_features.is_empty() && !configure_noop_features {
        return default_device_and_queue();
    }
    if is_isolated_test_process() {
        let instance = create_instance();
        return create_device_with_features(&instance, required_features, configure_noop_features);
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
        let out = cached.clone();
        drop(entries);
        if out.is_some() {
            arm_thread_drain();
        }
        return out;
    }
    let created = create_device_with_features(instance, required_features, configure_noop_features);
    if let Some((ref device, _)) = created {
        register_cached_device(device);
    }
    entries.push((required_features, configure_noop_features, created.clone()));
    drop(entries);
    if created.is_some() {
        arm_thread_drain();
    }
    created
}

fn create_adapter_device_with_optional_features(
    instance: &rune_gpu::Instance,
    optional_mask: rune_gpu::Features,
) -> Option<GpuTriple> {
    let request = |adapter: rune_gpu::Adapter| {
        let required_features = adapter.features() & optional_mask;
        let desc = rune_gpu::DeviceDescriptor { required_features, ..Default::default() };
        let (device, queue) = rune_core::task::block_on(adapter.request_device(&desc)).ok()?;
        Some((adapter, device, queue))
    };
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let real = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    )
    .ok()
    .and_then(request);
    if real.is_some() {
        return real;
    }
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

/// Adapter, device, and queue requesting `adapter.features() & optional_mask`; cached for the
/// process in multi-test runs and owned per call in isolated single-test processes.
pub(crate) fn adapter_device_with_optional_features(
    optional_mask: rune_gpu::Features,
) -> Option<GpuTriple> {
    if is_isolated_test_process() {
        let instance = create_instance();
        return create_adapter_device_with_optional_features(&instance, optional_mask);
    }
    type Entry = (rune_gpu::Features, Option<GpuTriple>);
    static CACHE: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    let instance = shared_instance();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, cached)) = entries.iter().find(|(m, _)| *m == optional_mask) {
        let out = cached.clone();
        drop(entries);
        if out.is_some() {
            arm_thread_drain();
        }
        return out;
    }
    let created = create_adapter_device_with_optional_features(instance, optional_mask);
    if let Some((_, ref device, _)) = created {
        register_cached_device(device);
    }
    entries.push((optional_mask, created.clone()));
    drop(entries);
    if created.is_some() {
        arm_thread_drain();
    }
    created
}

#[test]
fn isolated_process_does_not_retain_real_device_in_static_cache() {
    if !is_isolated_test_process() {
        return;
    }
    let Some((device, queue)) = real_device_and_queue() else {
        return;
    };
    assert!(
        REAL.get().is_none(),
        "isolated per-test processes must drop real GPU devices instead of pinning them in a static",
    );
    drop((queue, device));
}

//! Rune's direct native Apple Metal backend.

#![allow(dead_code)]

#[doc(hidden)]
pub mod bench;
mod binding;
mod builtin;
#[cfg(test)]
mod builtin_tests;
mod cache;
mod cache_temp;
mod clear;
mod compute;
mod device;
mod encode;
pub mod exports;
mod external_texture;
mod format;
mod layout;
mod pass;
mod pipeline;
mod pipeline_check;
mod pool;
mod query;
mod queue;
mod resource;
mod resource_check;
mod shader;
mod store;
mod submit;
pub(crate) mod surface;
mod trim;
#[cfg(test)]
mod trim_tests;
mod upload_ring;
#[cfg(test)]
mod upload_ring_tests;
mod write_check;

use rune_objc::foundation::{NSError, NSProcessInfo};
use rune_objc::metal::{MTLDevice, MTLGPUFamily, copy_all_devices};
use rune_objc::{AnyObject, BOOL, Class, Retained, Sel, autoreleasepool, from_objc_bool, msg_send};

pub use crate::surface_hdr::EdrMetadata;
pub(crate) use device::{MetalDevice, Shared};

pub type Obj<T> = Retained<T>;

#[allow(unsafe_code)]
pub(crate) fn error_string(err: Option<Retained<AnyObject>>) -> String {
    match err {
        Some(e) => {
            // SAFETY: Metal error out-pointers are valid `NSError` instances when non-null.
            let ns_err = unsafe { e.cast::<NSError>() };
            ns_err.localized_description().to_string_utf8()
        }
        None => "unknown Metal error".into(),
    }
}

#[allow(unsafe_code)]
pub(super) fn error_code_and_message(err: Option<Retained<AnyObject>>) -> (isize, String) {
    match err {
        Some(e) => {
            // SAFETY: Metal error out-pointers are valid `NSError` instances when non-null.
            let ns_err = unsafe { e.cast::<NSError>() };
            (ns_err.code(), ns_err.localized_description().to_string_utf8())
        }
        None => (-1, "unknown Metal error".into()),
    }
}

fn os_version() -> (isize, isize, isize) {
    static VER: std::sync::OnceLock<(isize, isize, isize)> = std::sync::OnceLock::new();
    *VER.get_or_init(|| {
        let v = NSProcessInfo::process_info().operating_system_version();
        (v.majorVersion, v.minorVersion, v.patchVersion)
    })
}

pub(super) fn os_at_least(
    macos: (isize, isize, isize),
    ios: (isize, isize, isize),
    tvos: (isize, isize, isize),
    visionos: (isize, isize, isize),
) -> bool {
    let min = if cfg!(target_os = "macos") {
        macos
    } else if cfg!(target_os = "ios") {
        ios
    } else if cfg!(target_os = "tvos") {
        tvos
    } else if cfg!(target_os = "visionos") {
        visionos
    } else {
        return false;
    };
    os_version() >= min
}

#[allow(unsafe_code)]
#[inline]
pub(super) fn responds_to(obj: &AnyObject, sel: Sel) -> bool {
    // SAFETY: `obj` is a live Objective-C object; `-respondsToSelector:` returns `BOOL`.
    let ok: BOOL = unsafe { msg_send![obj, respondsToSelector: sel] };
    from_objc_bool(ok)
}

#[allow(unsafe_code)]
#[inline]
pub(super) fn is_kind_of_class(obj: &AnyObject, cls: &Class) -> bool {
    // SAFETY: `obj` is a live Objective-C object and `cls` is a registered `Class`.
    let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: std::ptr::from_ref(cls)] };
    from_objc_bool(ok)
}

/// Keeps memory a texture made outside this backend reads valid until GPU work completes.
pub type Owner = std::sync::Arc<dyn std::any::Any + Send + Sync>;

mod interop;
pub use interop::*;
use interop::{as_metal_buffer, as_metal_device, as_metal_encoder, as_metal_texture, MAX_IMMEDIATE_SIZE};

macro_rules! send_sync {
    ($($t:ty),*) => { $(
        // SAFETY: Metal devices, queues, resources and events are thread-safe; command buffers,
        // encoders and drawables are used by one thread at a time.
        #[allow(unsafe_code)]
        unsafe impl Send for $t {}
        // SAFETY: as above; shared Metal objects are thread-safe.
        #[allow(unsafe_code)]
        unsafe impl Sync for $t {}
    )* };
}
pub(crate) use send_sync;

#[cold]
#[inline(never)]
fn unsupported_message(what: std::fmt::Arguments<'_>) -> String {
    format!("Rune's Metal backend doesn't support {what}")
}

macro_rules! unsupported {
    ($($what:tt)*) => { panic!("{}", super::unsupported_message(format_args!($($what)*))) };
}
pub(crate) use unsupported;

macro_rules! unsupported_call {
    ($shared:expr, $($what:tt)*) => {{
        let shared: std::sync::Arc<super::Shared> = $shared;
        shared.report(crate::types::ErrorFilter::Validation, super::unsupported_message(format_args!($($what)*)));
    }};
}
pub(crate) use unsupported_call;

#[derive(Debug)]
struct MetalAdapter {
    device: Obj<MTLDevice>,
    caps: crate::features::MetalCapabilities,
    features: crate::types::Features,
}

impl MetalAdapter {
    fn new(device: Obj<MTLDevice>) -> Self {
        let caps = device::capabilities(&device);
        let features = crate::features::metal_features(caps);
        Self { device, caps, features }
    }
}
send_sync!(MetalAdapter);

#[allow(unsafe_code)]
fn devices() -> Vec<Obj<MTLDevice>> {
    autoreleasepool(|| {
        let arr = copy_all_devices();
        let mut out = Vec::with_capacity(arr.len());
        for i in 0..arr.len() {
            let Some(ptr) = arr.get_raw(i) else { continue };
            // SAFETY: `copy_all_devices` yields a `CFArray` of live `id<MTLDevice>` objects.
            if let Some(dev) = unsafe { Retained::retain_raw(ptr.cast_mut().cast::<MTLDevice>()) } {
                out.push(dev);
            }
        }
        out
    })
}

fn prefers_cpu_for_device(device: &MTLDevice) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let major = u32::try_from(os_version().0).unwrap_or(0);
    if major < crate::present_policy::MIN_MACOS_INTEL_CPU_FALLBACK_MAJOR {
        return false;
    }
    autoreleasepool(|| {
        let is_apple_silicon = device.supports_family(MTLGPUFamily::Apple1);
        if is_apple_silicon {
            return false;
        }
        let name = device.name().to_string();
        let has_metal3 = device.supports_family(MTLGPUFamily::Metal3);
        crate::present_policy::should_prefer_cpu_for_macos_gpu(major, &name, is_apple_silicon, has_metal3)
    })
}

fn any_device_matching(mut pred: impl FnMut(&MTLDevice) -> bool) -> bool {
    autoreleasepool(|| {
        let all = devices();
        if all.is_empty() {
            rune_objc::metal::create_system_default_device().is_some_and(|d| pred(&d))
        } else {
            all.iter().any(|d| pred(d))
        }
    })
}

/// Whether at least one Metal device on this host supports `MTLSharedEvent`
/// (required by Rune's native Metal submission pacing).
#[doc(hidden)]
pub fn has_shared_event_device() -> bool {
    any_device_matching(|d| device::probe(d).has_shared_event)
}

/// Whether at least one Metal device on this host supports `MTLSharedEvent` and is not deferred
/// to `CpuPainter` under `CpuFirst::Auto` (for example, Intel GPUs on `macOS >= 13`).
#[doc(hidden)]
pub fn has_auto_shared_event_device() -> bool {
    any_device_matching(|d| !prefers_cpu_for_device(d) && device::probe(d).has_shared_event)
}

/// Candidate Metal devices in Rune's evaluation order (`MTLCopyAllDevices`).
pub fn adapter_infos() -> Vec<crate::AdapterInfo> {
    autoreleasepool(|| devices().iter().map(|device| info(device)).collect())
}

thread_local! {
    /// Scoped `defer_intel_macos` policy supplied by callers that already resolved `CpuFirst`
    /// (such as `prewarm::start_for`, `Host::create_gpu`, and `Host::reattach`).
    static DEFER_INTEL_MACOS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` with an explicit resolved `defer_intel_macos` policy for native Metal adapter
/// selection on the current thread, restoring the previous value on return or unwind.
#[doc(hidden)]
pub fn with_defer_intel_macos<R>(defer: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            DEFER_INTEL_MACOS.try_with(|slot| slot.set(self.0)).ok();
        }
    }
    let prev = DEFER_INTEL_MACOS.with(|slot| slot.replace(Some(defer)));
    let _reset = Reset(prev);
    f()
}

fn defer_intel_macos() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    if let Some(defer) = DEFER_INTEL_MACOS.try_with(std::cell::Cell::get).ok().flatten() {
        return defer;
    }
    let env_val = rune_core::env::var(crate::present_policy::CPU_FIRST_ENV);
    crate::present_policy::defer_macos_intel_for(true, env_val.as_deref())
}

fn preferred(
    devices: Vec<Obj<MTLDevice>>,
    power: crate::types::PowerPreference,
    defer_intel_macos: bool,
) -> Option<Obj<MTLDevice>> {
    if devices.len() <= 1 {
        return devices.into_iter().next();
    }
    let integrated = power != crate::types::PowerPreference::HighPerformance;
    let candidates: Vec<(bool, bool)> = devices
        .iter()
        .map(|d| (d.has_unified_memory(), defer_intel_macos && prefers_cpu_for_device(d)))
        .collect();
    let at = crate::present_policy::pick_preferred_macos_metal_index(
        &candidates,
        integrated,
        defer_intel_macos,
    )?;
    devices.into_iter().nth(at)
}

fn info(device: &MTLDevice) -> crate::types::AdapterInfo {
    autoreleasepool(|| {
        let kind = if device.has_unified_memory() {
            crate::types::DeviceType::IntegratedGpu
        } else {
            crate::types::DeviceType::DiscreteGpu
        };
        let mut info = crate::types::AdapterInfo::new(kind, crate::types::Backend::Metal);
        info.name = device.name().to_string();
        info.driver = "rune metal".into();
        let is_physical_apple = device.supports_family(MTLGPUFamily::Apple1)
            && !crate::features::is_paravirtual_metal_device_name(&info.name);
        let (sg_min, sg_max) = crate::features::metal_subgroup_size_range(is_physical_apple);
        info.subgroup_min_size = sg_min;
        info.subgroup_max_size = sg_max;
        info
    })
}

fn limits(
    device: &MTLDevice,
    caps: crate::features::MetalCapabilities,
) -> crate::types::Limits {
    let buffer = (device.max_buffer_length() as u64).min(u64::from(u32::MAX));
    let storage = buffer & !(u64::from(crate::types::STORAGE_BINDING_SIZE_ALIGNMENT) - 1);
    let threads = device.max_threads_per_threadgroup();
    let apple4 = device.supports_family(MTLGPUFamily::Apple4);
    crate::types::Limits {
        max_texture_dimension_1d: 16384,
        max_texture_dimension_2d: 16384,
        max_texture_array_layers: 2048,
        max_color_attachments: crate::features::max_color_attachments(caps),
        max_color_attachment_bytes_per_sample: crate::features::max_color_attachment_bytes_per_sample(apple4, caps),
        max_immediate_size: MAX_IMMEDIATE_SIZE,
        max_buffer_size: buffer,
        max_storage_buffer_binding_size: storage,
        max_uniform_buffer_binding_size: buffer,
        max_compute_workgroup_storage_size: device.max_threadgroup_memory_length() as u32,
        max_compute_invocations_per_workgroup: threads.width as u32,
        max_compute_workgroup_size_x: threads.width as u32,
        max_compute_workgroup_size_y: threads.height as u32,
        max_compute_workgroup_size_z: threads.depth as u32,
        ..crate::types::Limits::default()
    }
}

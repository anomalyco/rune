//! Rune's native Metal backend, macOS's default (research/34), through wgpu's
//! `custom` backend, so compositors and the frame loop keep calling wgpu types.
//!
//! Shaders stay WGSL: naga translates each pipeline's entry points to MSL with the pipeline
//! layout's slots, as wgpu-hal does, minus its vertex pulling (vertex inputs use a vertex
//! descriptor). The uber shader instead loads `uber_native.metallib`, that MSL precompiled, and
//! Rune's other pipelines take theirs from `builtin_native.metallib` (`builtin`). Buffers are
//! `MTLStorageModeShared`; textures are private.
//!
//! A command encoder records one `MTLCommandBuffer` with unretained references: everything it
//! uses is kept alive until the queue's `MTLSharedEvent` reaches that buffer's value. A submit
//! that drew into a drawable holds its buffer, and `Queue::present` presents the drawable on it
//! and commits it, so a frame is one command buffer.
//!
//! The CPU writes buffers in place (`store`): `Staging` and `Frame::write_buffer` writes always,
//! swapping in a spare storage while the GPU still reads the current one, and
//! `Queue::write_buffer` when no recorded command uses the buffer. Writes to buffers the GPU
//! writes, and `write_texture`, stage through a blit buffer committed ahead of the next submit,
//! as wgpu orders them. Map and work-done callbacks run from `Device::poll` and `Queue::submit`
//! once their work has finished.
//!
//! Rune's layer tweaks (materials, present timing, transactions, occlusion) reach this backend's
//! CAMetalLayer through `gpu::with_layer`. Video planes from CoreVideo wrap as textures
//! (`texture_from_raw`) whose owner the bind groups and command buffers using them keep, and
//! bind through `wgpu::ExternalTexture` / WGSL `texture_external` (`EXTERNAL_TEXTURE`) via
//! Naga's 3-plane + `NagaExternalTextureParams` MSL lowering.
//! Pipeline caches (`PIPELINE_CACHE`) keep pipelines' GPU code in an `MTLBinaryArchive` (`cache`).
//! Compute passes (including indirect dispatches), occlusion queries (`QueryType::Occlusion`),
//! pass-boundary and between-pass timestamps (`TIMESTAMP_QUERY`,
//! `TIMESTAMP_QUERY_INSIDE_ENCODERS`, and `TIMESTAMP_QUERY_INSIDE_PASSES` when hardware supports
//! draw/dispatch boundary sampling), `mach_absolute_time` presentation timestamps, immediates
//! (`IMMEDIATES`, set as inline vertex and fragment bytes,
//! up to Metal's 4 KB), and per-device capability-gated `FLOAT32_FILTERABLE`,
//! `RG11B10UFLOAT_RENDERABLE`, `SHADER_F16`, and BC/ETC2/ASTC compressed textures (`crate::features`, `format`) are as wgpu-hal's. New textures read as zero, as wgpu promises. A
//! pipeline without a layout derives one from its shaders, as wgpu-core does (`derive`).
//! Depth/stencil attachments, multisampled color and depth passes with resolve targets, indirect
//! draws (`draw_indirect`, `draw_indexed_indirect`, `multi_draw_indirect`,
//! `multi_draw_indexed_indirect`, and `INDIRECT_FIRST_INSTANCE` on `Apple3+` / `Mac2` /
//! `Metal3`), recorded/replayed render bundles (`bundle`), and Tier 2 argument-buffer binding
//! arrays (`arg_buffer`: `TEXTURE_BINDING_ARRAY`, `BUFFER_BINDING_ARRAY`,
//! `STORAGE_RESOURCE_BINDING_ARRAY`, non-uniform indexing, and `PARTIALLY_BOUND_BINDING_ARRAY`),
//! and hardware ray queries (`ray_query`: `EXPERIMENTAL_RAY_QUERY`, BLAS/TLAS triangle and AABB
//! builds, refits, asynchronous BLAS compaction, render and compute `AccelerationStructure`
//! bindings, with `MTLResidencySet` on macOS 15+ and `useResource` fallback on macOS 13–14) are
//! supported. GPU-driven count indirect draws (`MULTI_DRAW_INDIRECT_COUNT`), uniform buffer
//! non-uniform indexing (`UNIFORM_BUFFER_BINDING_ARRAYS`), acceleration structure binding arrays,
//! ray-tracing pipelines, ray-hit vertex return (all also unadvertised in `wgpu-hal` on Metal),
//! pipeline statistics queries, and mesh shaders are not implemented. A command using
//! an unsupported operation is skipped and reported as a validation error naming the way back to
//! wgpu (`unsupported_call!`), as wgpu reports errors: to the innermost error scope, else
//! `Device::on_uncaptured_error`'s handler, else as a panic. A call that must return an object
//! this backend can't make (a mesh pipeline) panics naming it (`unsupported!`).

mod arg_buffer;
#[doc(hidden)]
pub mod bench;
mod binding;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod binding_array_tests;
mod builtin;
#[cfg(test)]
mod builtin_tests;
mod bundle;
#[cfg(all(test, target_os = "macos", feature = "wgpu-metal-fallback"))]
mod bundle_tests;
mod cache;
#[cfg(test)]
mod cache_tests;
mod clear;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod clear_tests;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod compact_wide_color_tests;
mod compute;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod compressed_tests;
#[cfg(test)]
mod compute_tests;
#[cfg(all(test, target_os = "macos", feature = "wgpu-metal-fallback"))]
mod core_formats_tests;
mod derive;
#[cfg(all(test, target_os = "macos", feature = "wgpu-metal-fallback"))]
mod depth_msaa_tests;
#[cfg(all(test, feature = "metal-wgsl-compiler", feature = "wgpu-metal-fallback"))]
mod derive_tests;
mod device;
mod encode;
#[cfg(test)]
mod encode_tests;
pub mod exports;
#[cfg(all(test, wgpu_backend))]
mod errors_tests;
mod external_texture;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod external_texture_tests;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod feature_tests;
mod format;
mod layout;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod mipmap_tests;
mod pass;
mod pipeline;
mod pool;
#[cfg(test)]
mod pool_tests;
mod query;
#[cfg(all(test, target_os = "macos", feature = "wgpu-metal-fallback"))]
mod query_tests;
mod queue;
#[cfg(feature = "metal-ray-query")]
mod ray_query;
#[cfg(all(test, wgpu_backend, target_os = "macos", feature = "metal-ray-query"))]
mod ray_query_tests;
mod resource;
mod shader;
#[cfg(all(test, feature = "metal-wgsl-compiler"))]
mod shader_tests;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod shared_compressed_tests;
#[cfg(all(test, target_os = "macos", feature = "metal-wgsl-compiler"))]
mod shared_lazy_tests;
mod store;
#[cfg(test)]
mod store_tests;
mod submit;
pub(crate) mod surface;
#[cfg(all(test, wgpu_backend, target_os = "macos"))]
mod surface_tests;
#[cfg(all(test, wgpu_backend))]
mod tests;
#[cfg(all(test, feature = "metal-wgsl-compiler"))]
mod texture_tests;
#[cfg(feature = "metal-wgsl-compiler")]
mod wgsl_compiler;
#[cfg(test)]
mod wgsl_hook_tests;
mod write_check;
#[cfg(test)]
mod write_check_tests;

use std::future::ready;
use std::pin::Pin;

#[cfg(target_os = "macos")]
use objc2_metal::MTLCopyAllDevices;
use objc2_metal::MTLDevice;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use wgpu::custom::*;

pub use crate::surface_hdr::EdrMetadata;
pub(crate) use device::{MetalDevice, Shared};

pub type Obj<P> = Retained<ProtocolObject<P>>;

/// Keeps memory a texture made outside this backend reads valid, as long as the texture, its
/// views, bind groups using them, or a command buffer using those is alive.
pub type Owner = std::sync::Arc<dyn std::any::Any + Send + Sync>;

mod interop;
pub use interop::*;
use interop::{as_metal_buffer, as_metal_device, as_metal_encoder, as_metal_texture, MAX_IMMEDIATE_SIZE};

macro_rules! send_sync {
    ($($t:ty),*) => { $(
        // SAFETY: Metal devices, queues, resources and events are thread-safe; command buffers,
        // encoders and drawables are used by one thread at a time, as wgpu's handles are.
        #[allow(unsafe_code)]
        unsafe impl Send for $t {}
        // SAFETY: as above; shared Metal objects are thread-safe and single-thread handles follow wgpu's contract.
        #[allow(unsafe_code)]
        unsafe impl Sync for $t {}
    )* };
}
pub(crate) use send_sync;

/// What a call this backend doesn't implement says, naming the way back to wgpu.
#[cold]
#[inline(never)]
fn unsupported_message(what: std::fmt::Arguments<'_>) -> String {
    format!("Rune's Metal backend doesn't support {what}; draw with wgpu instead: App::gpu_backend(GpuBackend::Wgpu) or RUNE_GPU_BACKEND=wgpu")
}

/// Panics for a wgpu feature this backend doesn't implement, in a call that must return an object
/// it can't make (a pass, a pipeline, a bundle).
macro_rules! unsupported {
    ($($what:tt)*) => { panic!("{}", super::unsupported_message(format_args!($($what)*))) };
}
pub(crate) use unsupported;

/// Reports a wgpu feature this backend doesn't implement as a validation error, as wgpu reports
/// a call it refuses (`Shared::report`: the error scope, else `Device::on_uncaptured_error`),
/// and skips the call. `$shared` is an `Arc<Shared>`, taken before reporting.
macro_rules! unsupported_call {
    ($shared:expr, $($what:tt)*) => {{
        let shared: std::sync::Arc<super::Shared> = $shared;
        shared.report(wgpu::ErrorFilter::Validation, super::unsupported_message(format_args!($($what)*)));
    }};
}
pub(crate) use unsupported_call;

#[derive(Debug)]
#[cfg_attr(not(wgpu_backend), allow(dead_code))]
struct MetalInstance;

impl InstanceInterface for MetalInstance {
    fn new(_: wgpu::InstanceDescriptor) -> Self { MetalInstance }
    #[allow(unsafe_code)]
    unsafe fn create_surface(&self, target: wgpu::SurfaceTargetUnsafe) -> Result<DispatchSurface, wgpu::CreateSurfaceError> {
        // SAFETY: caller upholds `InstanceInterface::create_surface`'s contract that `target` names a live layer or view.
        Ok(unsafe { surface::create(target) })
    }
    fn request_adapter(&self, options: &wgpu::RequestAdapterOptions<'_, '_>) -> Pin<Box<dyn RequestAdapterFuture>> {
        let Some(device) = preferred(devices(), options.power_preference) else {
            return Box::pin(ready(Err(wgpu::RequestAdapterError::NotFound {
                active_backends: wgpu::Backends::METAL,
                requested_backends: wgpu::Backends::METAL,
                supported_backends: wgpu::Backends::METAL,
                no_fallback_backends: wgpu::Backends::empty(),
                no_adapter_backends: wgpu::Backends::METAL,
                incompatible_surface_backends: wgpu::Backends::empty(),
            })));
        };
        Box::pin(ready(Ok(DispatchAdapter::custom(MetalAdapter::new(device)))))
    }
    fn poll_all_devices(&self, _: bool) -> bool { true }
    fn wgsl_language_features(&self) -> wgpu::WgslLanguageFeatures { wgpu::WgslLanguageFeatures::empty() }
    fn enumerate_adapters(&self, _: wgpu::Backends) -> Pin<Box<dyn EnumerateAdapterFuture>> {
        Box::pin(ready(devices().into_iter().map(|device| DispatchAdapter::custom(MetalAdapter::new(device))).collect()))
    }
}

#[derive(Debug)]
struct MetalAdapter {
    device: Obj<dyn MTLDevice>,
    caps: crate::features::MetalCapabilities,
    features: wgpu::Features,
}

impl MetalAdapter {
    fn new(device: Obj<dyn MTLDevice>) -> Self {
        let caps = device::capabilities(&device);
        #[cfg_attr(feature = "metal-ray-query", allow(unused_mut))]
        let mut features = crate::features::metal_features(caps);
        #[cfg(not(feature = "metal-ray-query"))]
        features.remove(wgpu::Features::EXPERIMENTAL_RAY_QUERY);
        Self { device, caps, features }
    }
}
send_sync!(MetalAdapter);

/// The Mac's GPUs, as wgpu-hal lists them. Not `MTLCreateSystemDefaultDevice` on macOS: to find
/// the main display's GPU it connects to the window server, which costs a fresh process about 8 ms
/// more (14 ms instead of 5.5 on an M-series Mac), on every headless run and on a launch's prewarm.
fn devices() -> Vec<Obj<dyn MTLDevice>> {
    #[cfg(target_os = "macos")]
    {
        MTLCopyAllDevices().to_vec()
    }
    #[cfg(not(target_os = "macos"))]
    {
        objc2_metal::MTLCreateSystemDefaultDevice().into_iter().collect()
    }
}

/// Candidate Metal devices in Rune's evaluation order (`MTLCopyAllDevices` on macOS,
/// `MTLCreateSystemDefaultDevice` on iOS).
pub fn adapter_infos() -> Vec<crate::AdapterInfo> {
    devices()
        .iter()
        .map(|device| {
            let w = info(device);
            #[cfg(wgpu_backend)]
            {
                w
            }
            #[cfg(not(wgpu_backend))]
            {
                exports::convert::from_wgpu_adapter_info(w)
            }
        })
        .collect()
}

/// The first integrated GPU, or for `HighPerformance` the first discrete one, else the first: the
/// order wgpu ranks adapters in.
fn preferred(devices: Vec<Obj<dyn MTLDevice>>, power: wgpu::PowerPreference) -> Option<Obj<dyn MTLDevice>> {
    let integrated = power != wgpu::PowerPreference::HighPerformance;
    let at = devices.iter().position(|d| d.hasUnifiedMemory() == integrated).unwrap_or(0);
    devices.into_iter().nth(at)
}

fn info(device: &ProtocolObject<dyn MTLDevice>) -> wgpu::AdapterInfo {
    let kind = if device.hasUnifiedMemory() { wgpu::DeviceType::IntegratedGpu } else { wgpu::DeviceType::DiscreteGpu };
    let mut info = wgpu::AdapterInfo::new(kind, wgpu::Backend::Metal);
    info.name = device.name().to_string();
    info.driver = "rune metal".into();
    info
}

/// What `device`, a Metal GPU of the Apple or Mac 2 families, can do, in wgpu's terms. Buffer and
/// binding sizes and compute workgroups are the device's own, as wgpu reports them: a compute
/// renderer sizing its work buffers from `Adapter::limits` isn't held to wgpu's defaults. Sizes
/// stop at `u32::MAX` as wgpu-core's do, since shaders read binding sizes as `u32`s.
fn limits(device: &ProtocolObject<dyn MTLDevice>, caps: crate::features::MetalCapabilities) -> wgpu::Limits {
    let buffer = (device.maxBufferLength() as u64).min(u64::from(u32::MAX));
    let storage = buffer & !(u64::from(wgpu::wgt::STORAGE_BINDING_SIZE_ALIGNMENT) - 1);
    let threads = device.maxThreadsPerThreadgroup();
    let apple4 = device.supportsFamily(objc2_metal::MTLGPUFamily::Apple4);
    let apple7 = device.supportsFamily(objc2_metal::MTLGPUFamily::Apple7);
    #[cfg(feature = "metal-ray-query")]
    let rq = crate::ray_query::adapter_limits(caps);
    #[cfg(not(feature = "metal-ray-query"))]
    let rq = crate::ray_query::RayQueryLimits::default();
    wgpu::Limits {
        max_texture_dimension_1d: 16384, max_texture_dimension_2d: 16384, max_texture_array_layers: 2048,
        max_color_attachments: crate::features::max_color_attachments(caps),
        max_color_attachment_bytes_per_sample: crate::features::max_color_attachment_bytes_per_sample(apple4, caps),
        max_immediate_size: MAX_IMMEDIATE_SIZE,
        max_binding_array_elements_per_shader_stage: crate::binding_array::max_elements_per_shader_stage(apple4, caps),
        max_binding_array_sampler_elements_per_shader_stage: crate::binding_array::max_sampler_elements_per_shader_stage(apple7, caps),
        max_blas_primitive_count: rq.max_blas_primitive_count,
        max_blas_geometry_count: rq.max_blas_geometry_count,
        max_tlas_instance_count: rq.max_tlas_instance_count,
        max_acceleration_structures_per_shader_stage: rq.max_acceleration_structures_per_shader_stage,
        max_buffers_and_acceleration_structures_per_shader_stage: crate::ray_query::MAX_BUFFERS_AND_ACCELERATION_STRUCTURES_PER_SHADER_STAGE,
        max_buffer_size: buffer, max_storage_buffer_binding_size: storage, max_uniform_buffer_binding_size: buffer,
        max_compute_workgroup_storage_size: device.maxThreadgroupMemoryLength() as u32,
        max_compute_invocations_per_workgroup: threads.width as u32,
        max_compute_workgroup_size_x: threads.width as u32,
        max_compute_workgroup_size_y: threads.height as u32,
        max_compute_workgroup_size_z: threads.depth as u32,
        ..wgpu::Limits::default()
    }
}

impl AdapterInterface for MetalAdapter {
    fn request_device(&self, desc: &wgpu::DeviceDescriptor<'_>) -> Pin<Box<dyn RequestDeviceFuture>> {
        Box::pin(ready(device::new(self.device.clone(), self.caps, self.features, desc).map(|(device, queue)| {
            (DispatchDevice::custom(device), DispatchQueue::custom(queue))
        })))
    }
    fn is_surface_supported(&self, _: &DispatchSurface) -> bool { true }
    fn features(&self) -> wgpu::Features {
        self.features
    }
    fn limits(&self) -> wgpu::Limits { limits(&self.device, self.caps) }
    fn downlevel_capabilities(&self) -> wgpu::DownlevelCapabilities {
        let mut downlevel = wgpu::DownlevelCapabilities::default();
        downlevel.flags.set(
            wgpu::DownlevelFlags::INDIRECT_EXECUTION,
            crate::features::supports_indirect_first_instance(self.caps),
        );
        downlevel
    }
    fn get_info(&self) -> wgpu::AdapterInfo { info(&self.device) }
    fn get_texture_format_features(&self, format: wgpu::TextureFormat) -> wgpu::TextureFormatFeatures {
        let samples = crate::features::SampleCounts {
            x2: self.device.supportsTextureSampleCount(2),
            x4: self.device.supportsTextureSampleCount(4),
            x8: self.device.supportsTextureSampleCount(8),
        };
        crate::features::texture_format_features(format, self.features, samples)
    }
    fn get_presentation_timestamp(&self) -> wgpu::PresentationTimestamp { query::presentation_timestamp() }
    fn cooperative_matrix_properties(&self) -> Vec<wgpu::wgt::CooperativeMatrixProperties> { Vec::new() }
}

/// Internal `wgpu::custom` test harness shared by low-level Metal unit tests that exercise
/// `MetalInstance` / `MetalDevice` through `wgpu::custom` even when `direct_metal` is active.
#[cfg(test)]
#[allow(dead_code)]
pub(super) mod custom_test {
    pub(super) fn instance() -> wgpu::Instance {
        super::init_direct_hooks();
        wgpu::Instance::from_custom(super::MetalInstance)
    }

    pub(super) fn gpu() -> (wgpu::Device, wgpu::Queue) {
        let adapter = rune_core::task::block_on(instance().request_adapter(&Default::default())).unwrap();
        rune_core::task::block_on(adapter.request_device(&Default::default())).unwrap()
    }

    pub(super) fn clear<'e>(encoder: &'e mut wgpu::CommandEncoder, view: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hud"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.2, a: 0.4 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        })
    }

    pub(super) fn write_in_place(buffer: &wgpu::Buffer, offset: u64, data: &[u8]) -> bool {
        let Some(b) = buffer.as_custom::<super::resource::MetalBuffer>() else { return false };
        super::interop::write_metal_buffer_in_place(b, offset, data)
    }
}

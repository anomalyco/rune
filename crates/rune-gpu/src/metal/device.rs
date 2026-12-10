//! The device: what it shares with its queue, and the resources it makes.

#![allow(unsafe_code)]

use std::future::ready;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, AtomicU64, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicU32;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
#[cfg(debug_assertions)]
use objc2_metal::MTLEvent;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2_metal::{MTLArgumentBuffersTier, MTLCommandQueue, MTLDepthStencilDescriptor, MTLDepthStencilState, MTLDevice, MTLGPUFamily, MTLLanguageVersion, MTLLibrary, MTLSharedEvent};
use parking_lot::Mutex;
use wgpu::custom::*;

use super::cache::PipelineCache;
use super::encode::{MetalEncoder, Zeros, zero_shared_texture, zero_texture};
use super::layout::{BindGroup, BindGroupLayout, PipelineLayout};
use super::resource::{Live, MetalBuffer, MetalSampler, MetalTexture};
use super::shader::ShaderModule;
use super::queue::MetalQueue;
use super::submit::{Callback, State};
use super::{Obj, info, send_sync};

/// One-shot fault-injection flags for unit-testing nullable Metal returns without exhausting memory.
#[cfg(test)]
pub(super) mod fault {
    pub(crate) const BUFFER: u32 = 1 << 0;
    pub(crate) const BUFFER_BYTES: u32 = 1 << 1;
    pub(crate) const TEXTURE: u32 = 1 << 2;
    pub(crate) const TEXTURE_VIEW: u32 = 1 << 3;
    pub(crate) const SAMPLER: u32 = 1 << 4;
    pub(crate) const COUNTER_SETS: u32 = 1 << 5;
    pub(crate) const COUNTER_BUFFER_OOM: u32 = 1 << 6;
    pub(crate) const COUNTER_BUFFER_INVALID: u32 = 1 << 7;
    pub(crate) const DEPTH_STENCIL: u32 = 1 << 8;
    pub(crate) const ZEROS: u32 = 1 << 9;
    pub(crate) const COMMAND_BUFFER: u32 = 1 << 10;
    pub(crate) const BLIT_ENCODER: u32 = 1 << 11;
    pub(crate) const CLEAR_ENCODER: u32 = 1 << 12;
    pub(crate) const RENDER_ENCODER: u32 = 1 << 13;
    pub(crate) const COMPUTE_ENCODER: u32 = 1 << 14;
    pub(crate) const OCCLUSION_BUFFER: u32 = 1 << 15;
    pub(crate) const TIMESTAMP_SCRATCH: u32 = 1 << 16;
    pub(crate) const ARGUMENT_BUFFER: u32 = 1 << 17;
    pub(crate) const ACCELERATION_STRUCTURE: u32 = 1 << 18;
    pub(crate) const ACCEL_ENCODER: u32 = 1 << 19;
}

/// The device, its one queue, the event every command buffer signals on completion, and the
/// submission state behind it.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(super) device: Obj<dyn MTLDevice>,
    pub(super) queue: Obj<dyn MTLCommandQueue>,
    pub(super) event: Obj<dyn MTLSharedEvent>,
    /// Highest MSL `(major, minor)` version accepted by `device`'s compiler, packed via
    /// `crate::msl_version::encode_msl_version` and lowered monotonically on version rejection.
    msl: AtomicU16,
    /// Set when a precompiled `builtin_native.metallib` function fails pipeline creation on this
    /// device, so later pipelines compile from WGSL at `msl_lang()`.
    builtin_disabled: AtomicBool,
    /// Whether sampled textures on this device use `MTLStorageMode::Shared` (`crate::shared_texture`).
    shared_textures: AtomicBool,
    /// Active per-device color render target limit (`<= 8` on `Apple2+`/`Mac2`/`Metal3`, `<= 4` on `Apple1`).
    pub(super) max_color_attachments: usize,
    /// Active per-device total color attachment bytes-per-sample limit.
    pub(super) max_color_attachment_bytes_per_sample: u32,
    /// Supported MSAA texture sample counts probed from `device`.
    pub(super) sample_counts: crate::features::SampleCounts,
    /// Whether `device` supports native indirect draw/dispatch argument buffers (`Apple3+`, `Mac2`, or `Metal3`).
    pub(super) supports_indirect: bool,
    /// Features enabled when this device was requested (used by blit mipgen, bundle, binding-array, and query checks).
    pub(super) device_features: wgpu::Features,
    /// Active per-device binding-array limits clamped to hardware capabilities.
    pub(super) binding_array_limits: crate::binding_array::BindingArrayLimits,
    /// Active per-device ray-query / acceleration-structure limits clamped to hardware capabilities.
    pub(super) ray_query_limits: crate::ray_query::RayQueryLimits,
    /// Whether this OS and device support `MTLResidencySet` (macOS 15+ / iOS 18+).
    supports_residency_set: bool,
    #[cfg(test)]
    force_legacy_residency: AtomicBool,
    /// Hardware counter-sampling points probed from `device`.
    pub(super) counter_caps: super::query::CounterCaps,
    /// Nanoseconds per timestamp counter tick (`83.333` on Intel Macs, `1.0` elsewhere).
    pub(super) timestamp_period: f32,
    pub(super) state: Mutex<State>,
    /// Buffers alive, for `Device::get_internal_counters`.
    pub(super) buffers: Arc<AtomicIsize>,
    /// Bind groups, textures, and render pipelines alive, likewise.
    bind_groups: Arc<AtomicIsize>,
    pub(super) textures: Arc<AtomicIsize>,
    pub(super) render_pipelines: Arc<AtomicIsize>,
    /// Encoders that made a command buffer not yet submitted or dropped. While none has, every
    /// recorded command that reads a buffer's storage was submitted.
    pub(super) recording: AtomicUsize,
    /// `MTLBlitCommandEncoder` instances created on this device.
    pub(super) blit_encoders: AtomicU64,
    /// Fast path flag indicating `spare_stores` tracks buffer stores with idle spares to trim.
    pub(super) has_spares: AtomicBool,
    /// Buffer stores holding spare allocations, trimmed after an idle cooldown.
    pub(super) spare_stores: Mutex<Vec<Weak<super::store::Store>>>,
    /// What new textures are zeroed from, made with the first.
    pub(super) zeros: OnceLock<Zeros>,
    /// Tiny scratch buffer touched by stage-boundary blit timestamp passes on Apple Silicon.
    timestamp_scratch: OnceLock<Arc<super::query::TimestampScratch>>,
    /// Lazy identity `NagaExternalTextureParams` uniform buffer for direct `TextureView` bindings.
    default_external_texture_params: OnceLock<Arc<super::store::Store>>,
    /// Small shared zero buffer used for acceleration-structure size queries and empty TLAS builds.
    rt_zero_buffer: OnceLock<Arc<super::resource::BufferRaw>>,
    /// Default depth-stencil state (compare `Always`, writes off, stencil off), bound when
    /// resetting a render pass instead of passing `nil` to `setDepthStencilState:`.
    default_depth_stencil: OnceLock<Obj<dyn MTLDepthStencilState>>,
    /// Rune's precompiled pipelines, loaded lazily and released on shader-module trim.
    pub(super) builtin: Mutex<crate::builtin_lib::BuiltinLibState<Obj<dyn MTLLibrary>>>,
    /// Whether the GPU stopped running this queue's work, and who hears it.
    pub(super) lost: Mutex<Lost>,
    /// Held while one thread runs the callbacks retired work owes, so they run in order: a
    /// loss's before the work-done callbacks of what failed (`submit::Shared::retire`).
    pub(super) dispatch: Mutex<()>,
    /// Active `Device::push_error_scope` stack for capturing shader and pipeline errors.
    pub(super) scopes: Mutex<ErrorScopes>,
    /// `Device::on_uncaptured_error`'s handler: errors no scope captured go to it (`report`).
    uncaptured: Mutex<Option<Uncaptured>>,
    #[cfg(test)]
    faults: AtomicU32,
}

#[derive(Clone)]
struct Uncaptured(Arc<dyn wgpu::UncapturedErrorHandler>);

impl std::fmt::Debug for Uncaptured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Uncaptured") }
}
send_sync!(Shared);

/// Active wgpu error scopes pushed on this device, innermost at the back, scoped per thread
/// (matching `wgpu-core`'s thread-local error scope stacks so background pipeline compilation
/// cannot collide with UI-thread scopes).
#[derive(Default)]
pub(super) struct ErrorScopes {
    next: u32,
    stack: Vec<(u32, std::thread::ThreadId, wgpu::ErrorFilter, Option<wgpu::Error>)>,
}

impl std::fmt::Debug for ErrorScopes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErrorScopes").field("depth", &self.stack.len()).finish()
    }
}

/// The device's loss (`Device::set_device_lost_callback`), reported either through a failed
/// command buffer (`submit::failed`) or an explicit `Device::destroy`.
pub(super) struct Lost {
    pub(super) reason: wgpu::DeviceLostReason,
    pub(super) message: Option<String>,
    pub(super) callback: Option<BoxDeviceLostCallback>,
}

impl Default for Lost {
    fn default() -> Self {
        Self { reason: wgpu::DeviceLostReason::Unknown, message: None, callback: None }
    }
}

impl std::fmt::Debug for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lost").field("reason", &self.reason).field("message", &self.message).finish_non_exhaustive()
    }
}

fn error(filter: wgpu::ErrorFilter, message: String) -> wgpu::Error {
    let source = Box::new(std::io::Error::other(message.clone()));
    match filter {
        wgpu::ErrorFilter::Validation => wgpu::Error::Validation { source, description: message },
        wgpu::ErrorFilter::OutOfMemory => wgpu::Error::OutOfMemory { source },
        wgpu::ErrorFilter::Internal => wgpu::Error::Internal { source, description: message },
    }
}

impl Shared {
    /// Records an error of `filter` into the current thread's innermost matching error scope,
    /// returning `true` when a scope captured it and `false` when no matching scope is active.
    pub(super) fn capture_error(&self, filter: wgpu::ErrorFilter, message: String) -> bool {
        let tid = std::thread::current().id();
        let mut scopes = self.scopes.lock();
        let Some((_, _, _, slot)) = scopes.stack.iter_mut().rev().find(|(_, thread, kind, _)| *thread == tid && *kind == filter) else {
            return false;
        };
        if slot.is_none() { *slot = Some(error(filter, message)); }
        true
    }

    /// Records an error into the current thread's innermost active error scope of any kind
    /// (preferring `Validation`, then `OutOfMemory`, then `Internal`), returning `true` when a
    /// scope captured it.
    pub(super) fn capture_any_error(&self, message: String) -> bool {
        let tid = std::thread::current().id();
        let mut scopes = self.scopes.lock();
        for filter in [wgpu::ErrorFilter::Validation, wgpu::ErrorFilter::OutOfMemory, wgpu::ErrorFilter::Internal] {
            if let Some((_, _, _, slot)) = scopes.stack.iter_mut().rev().find(|(_, thread, kind, _)| *thread == tid && *kind == filter) {
                if slot.is_none() { *slot = Some(error(filter, message)); }
                return true;
            }
        }
        false
    }

    /// Reports an error as wgpu does: to the current thread's innermost matching error scope,
    /// else to `Device::on_uncaptured_error`'s handler, else as a panic, as wgpu's default
    /// handler does.
    pub(super) fn report(&self, filter: wgpu::ErrorFilter, message: String) {
        if self.capture_error(filter, message.clone()) { return }
        let handler = self.uncaptured.lock().clone();
        match handler {
            Some(Uncaptured(handler)) => handler(error(filter, message)),
            None => panic!("{message}"),
        }
    }

    /// Records the first device loss `(reason, message)` under `st` and queues its callback at
    /// the front of `st.callbacks`. Returns `false` if the device was already lost.
    pub(super) fn record_lost(&self, st: &mut State, reason: wgpu::DeviceLostReason, message: String) -> bool {
        let mut lost = self.lost.lock();
        if lost.message.is_some() { return false }
        lost.reason = reason;
        lost.message = Some(message.clone());
        if let Some(f) = lost.callback.take() {
            st.callbacks.push_front((0, Callback::Lost(f, reason, message)));
        }
        true
    }

    /// Marks the device lost once with `(reason, message)`, enqueues its device-lost callback
    /// ahead of pending work-done and map callbacks, and dispatches them in order.
    pub(super) fn mark_lost(&self, reason: wgpu::DeviceLostReason, message: String) {
        {
            let mut st = self.state.lock();
            if !self.record_lost(&mut st, reason, message) { return }
        }
        self.dispatch();
    }

    /// A cached default `MTLDepthStencilState` (compare `Always`, depth writes off, no stencil)
    /// for resetting a render encoder without passing `nil` to `setDepthStencilState:`. Reports
    /// `OutOfMemory` and returns `None` if Metal refuses allocation, retrying on later calls.
    pub(super) fn default_depth_stencil(&self) -> Option<&ProtocolObject<dyn MTLDepthStencilState>> {
        if let Some(state) = self.default_depth_stencil.get() {
            return Some(state);
        }
        #[cfg(test)]
        if self.take_fault(fault::DEPTH_STENCIL) {
            self.report(wgpu::ErrorFilter::OutOfMemory, "Metal could not create default depth stencil state".to_owned());
            return None;
        }
        let desc = MTLDepthStencilDescriptor::new();
        let Some(state) = self.device.newDepthStencilStateWithDescriptor(&desc) else {
            self.report(wgpu::ErrorFilter::OutOfMemory, "Metal could not create default depth stencil state".to_owned());
            return None;
        };
        if let Err(other) = self.default_depth_stencil.set(state) {
            drop(other);
        }
        self.default_depth_stencil.get().map(|s| &**s)
    }

    /// The shared zero-fill buffer used to eagerly clear new Private textures. Reports
    /// `OutOfMemory` and returns `None` if Metal refuses allocation, retrying on later calls.
    pub(super) fn zeros(&self) -> Option<&Zeros> {
        if let Some(zeros) = self.zeros.get() {
            return Some(zeros);
        }
        let Some(zeros) = Zeros::new(self) else {
            self.report(wgpu::ErrorFilter::OutOfMemory, "Metal could not create texture zero-fill buffer".to_owned());
            return None;
        };
        if let Err(other) = self.zeros.set(zeros) {
            drop(other);
        }
        self.zeros.get()
    }

    /// Stable per-logical-device identity (matching `metal::device_identity`).
    pub(super) fn device_id(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    /// Identity `NagaExternalTextureParams` uniform buffer used when a `TextureView` is bound
    /// directly to `BindingType::ExternalTexture`. Reports `OutOfMemory` and returns `None` if
    /// allocation fails, retrying on later calls.
    pub(super) fn default_external_texture_params(&self) -> Option<Arc<super::store::Store>> {
        if let Some(store) = self.default_external_texture_params.get() {
            return Some(Arc::clone(store));
        }
        let Some(store) = super::external_texture::new_default_params_store(self) else {
            self.report(
                wgpu::ErrorFilter::OutOfMemory,
                "Metal could not allocate default external texture params buffer".to_owned(),
            );
            return None;
        };
        if let Err(other) = self.default_external_texture_params.set(store) {
            drop(other);
        }
        self.default_external_texture_params.get().map(Arc::clone)
    }

    /// Tiny shared scratch buffer written inside stage-boundary blit timestamp passes so Apple
    /// Silicon does not elide an empty blit encoder. Reports `OutOfMemory` and returns `None` if
    /// allocation fails, retrying on later calls.
    pub(super) fn timestamp_scratch(&self) -> Option<Arc<super::query::TimestampScratch>> {
        if let Some(scratch) = self.timestamp_scratch.get() {
            return Some(Arc::clone(scratch));
        }
        let Some(scratch) = super::query::TimestampScratch::new(self) else {
            self.report(
                wgpu::ErrorFilter::OutOfMemory,
                "Metal could not create timestamp scratch buffer".to_owned(),
            );
            return None;
        };
        if let Err(other) = self.timestamp_scratch.set(Arc::new(scratch)) {
            drop(other);
        }
        self.timestamp_scratch.get().map(Arc::clone)
    }

    /// Current MSL `(major, minor)` version used for runtime WGSL-to-MSL compilation.
    pub(super) fn msl_lang(&self) -> (u8, u8) {
        crate::msl_version::decode_msl_version(self.msl.load(Ordering::Relaxed))
    }

    /// Monotonically lowers the cached MSL `(major, minor)` version after the compiler accepts
    /// `lang` following a higher-version rejection.
    pub(super) fn lower_msl_lang(&self, lang: (u8, u8)) {
        let encoded = crate::msl_version::encode_msl_version(lang);
        let prev = self.msl.fetch_min(encoded, Ordering::Relaxed);
        if prev > encoded {
            let prev_lang = crate::msl_version::decode_msl_version(prev);
            eprintln!(
                "rune-gpu: Metal compiler rejected MSL {}.{}; downgraded to MSL {}.{}",
                prev_lang.0, prev_lang.1, lang.0, lang.1,
            );
        }
    }

    /// Whether `builtin_native.metallib` (precompiled with `-std=metal3.0`) may be used on this
    /// device.
    pub(super) fn builtin_usable(&self) -> bool {
        !self.builtin_disabled.load(Ordering::Relaxed)
            && self.msl_lang() >= crate::msl_version::BUILTIN_MIN_MSL
    }

    /// Disables `builtin_native.metallib` on this device after a precompiled function fails
    /// pipeline creation so subsequent pipelines compile from WGSL at `msl_lang()`.
    pub(super) fn disable_builtin(&self) {
        self.builtin_disabled.store(true, Ordering::Relaxed);
        let _ = self.drop_builtin_shader_library();
    }

    /// Releases the cached precompiled `builtin_native.metallib` `MTLLibrary` (`Loaded -> Cold`).
    pub(super) fn drop_builtin_shader_library(&self) -> bool {
        super::builtin::drop_library(self)
    }

    /// Whether sampled textures on this device use `MTLStorageMode::Shared`.
    pub(super) fn shared_textures(&self) -> bool {
        self.shared_textures.load(Ordering::Relaxed)
    }

    /// Overrides `shared_textures` in tests so both the Shared (`replaceRegion`) and Private
    /// (staged blit) paths are exercised on every `Apple1`-capable Mac host.
    #[cfg(test)]
    pub(super) fn set_shared_textures(&self, on: bool) {
        self.shared_textures.store(on, Ordering::Relaxed);
    }

    /// Whether BLAS residency uses `MTLResidencySet` (macOS 15+ / iOS 18+) vs legacy `useResource`.
    pub(super) fn use_residency_set(&self) -> bool {
        #[cfg(test)]
        if self.force_legacy_residency.load(Ordering::Relaxed) {
            return false;
        }
        self.supports_residency_set
    }

    /// Forces the macOS 13–14 `useResource` fallback path in tests on macOS 15+ hosts.
    #[cfg(test)]
    pub(super) fn set_force_legacy_residency(&self, force: bool) {
        self.force_legacy_residency.store(force, Ordering::Relaxed);
    }

    /// Lazy 64-byte shared zero buffer for acceleration-structure size queries and empty TLAS builds.
    pub(super) fn rt_zero_buffer(&self) -> Option<&Arc<super::resource::BufferRaw>> {
        if let Some(buf) = self.rt_zero_buffer.get() {
            return Some(buf);
        }
        let buf = Arc::new(super::resource::BufferRaw::new(self, 64, Some("rune metal rt zero"))?);
        Some(self.rt_zero_buffer.get_or_init(|| buf))
    }

    /// The device is lost, and its callback hears it once (a command buffer's failure does it
    /// under the state lock: `submit::Shared::pop_completed`).
    #[cfg(test)]
    pub(super) fn lose(&self, message: String) {
        self.mark_lost(wgpu::DeviceLostReason::Unknown, message);
    }

    #[cfg(test)]
    pub(super) fn set_faults(&self, mask: u32) {
        self.faults.store(mask, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn take_fault(&self, bit: u32) -> bool {
        self.faults.fetch_and(!bit, Ordering::Relaxed) & bit != 0
    }
}

#[derive(Debug)]
pub(crate) struct MetalDevice {
    pub(crate) shared: Arc<Shared>,
    features: wgpu::Features,
    limits: wgpu::Limits,
}

fn device_class_responds_to(device: &ProtocolObject<dyn MTLDevice>, sel: Sel) -> bool {
    AnyObject::class(device.as_ref()).responds_to(sel)
}

/// Queries `-[MTLDevice supports32BitFloatFiltering]` when the OS and device class expose it.
pub(super) fn probe_float32_filtering(raw: &ProtocolObject<dyn MTLDevice>) -> Option<bool> {
    (objc2::available!(macos = 11.0, ios = 14.0, tvos = 16.0, visionos = 1.0)
        && device_class_responds_to(raw, objc2::sel!(supports32BitFloatFiltering)))
        .then(|| raw.supports32BitFloatFiltering())
}

/// Queries `-[MTLDevice supportsBCTextureCompression]` when the OS and device class expose it.
pub(super) fn probe_bc_texture_compression(raw: &ProtocolObject<dyn MTLDevice>) -> Option<bool> {
    (objc2::available!(macos = 11.0, ios = 16.4, tvos = 16.4, visionos = 1.0)
        && device_class_responds_to(raw, objc2::sel!(supportsBCTextureCompression)))
        .then(|| raw.supportsBCTextureCompression())
}

/// Queries whether `-[MTLDevice argumentBuffersSupport]` reports Tier 2 or higher.
pub(super) fn probe_argument_buffers_tier2(raw: &ProtocolObject<dyn MTLDevice>) -> bool {
    objc2::available!(macos = 10.13, ios = 11.0, tvos = 11.0, visionos = 1.0)
        && device_class_responds_to(raw, objc2::sel!(argumentBuffersSupport))
        && raw.argumentBuffersSupport() >= MTLArgumentBuffersTier::Tier2
}

/// Queries whether both `supportsRaytracing` and `supportsRaytracingFromRender` are true.
pub(super) fn probe_raytracing(raw: &ProtocolObject<dyn MTLDevice>) -> bool {
    objc2::available!(macos = 12.0, ios = 15.0, tvos = 16.0, visionos = 1.0)
        && device_class_responds_to(raw, objc2::sel!(supportsRaytracing))
        && raw.supportsRaytracing()
        && device_class_responds_to(raw, objc2::sel!(supportsRaytracingFromRender))
        && raw.supportsRaytracingFromRender()
}

/// Queries whether `MTLResidencySet` is available on this OS and device (macOS 15+ / iOS 18+).
pub(super) fn probe_residency_set(raw: &ProtocolObject<dyn MTLDevice>) -> bool {
    objc2::available!(macos = 15.0, ios = 18.0, tvos = 18.0, visionos = 2.0)
        && device_class_responds_to(raw, objc2::sel!(newResidencySetWithDescriptor:error:))
}

/// Probes the hardware and MSL capabilities of `device`.
pub(super) fn capabilities(device: &Obj<dyn MTLDevice>) -> crate::features::MetalCapabilities {
    let raw = &**device;
    let float32_filtering = probe_float32_filtering(raw);
    let bc_texture_compression = probe_bc_texture_compression(raw);
    let argument_buffers_tier2 = probe_argument_buffers_tier2(raw);
    let supports_raytracing = probe_raytracing(raw);
    let counter = super::query::probe_counter_caps(raw);
    crate::features::MetalCapabilities {
        timestamp_query: counter.timestamp_stage,
        timestamp_at_blit_boundary: counter.blit_boundary,
        timestamp_at_draw_boundary: counter.draw_boundary,
        timestamp_at_dispatch_boundary: counter.dispatch_boundary,
        statistic_counter_set: counter.statistic_set,
        apple1: raw.supportsFamily(MTLGPUFamily::Apple1),
        apple2: raw.supportsFamily(MTLGPUFamily::Apple2),
        apple3: raw.supportsFamily(MTLGPUFamily::Apple3),
        apple6: raw.supportsFamily(MTLGPUFamily::Apple6),
        apple9: raw.supportsFamily(MTLGPUFamily::Apple9),
        mac2: raw.supportsFamily(MTLGPUFamily::Mac2),
        metal3: raw.supportsFamily(MTLGPUFamily::Metal3),
        float32_filtering,
        bc_texture_compression,
        argument_buffers_tier2,
        supports_raytracing,
        msl_version: msl_version(raw).0,
    }
}

pub(super) fn new(
    device: Obj<dyn MTLDevice>,
    caps: crate::features::MetalCapabilities,
    supported_features: wgpu::Features,
    desc: &wgpu::DeviceDescriptor<'_>,
) -> Result<(MetalDevice, MetalQueue), wgpu::RequestDeviceError> {
    if desc.required_features.intersects(wgpu::Features::all_experimental_mask())
        && !desc.experimental_features.is_enabled()
    {
        return Err(wgpu::RequestDeviceError::from_message(
            "Experimental features require `ExperimentalFeatures::enabled()`".into(),
        ));
    }
    let unsupported = desc.required_features - supported_features;
    if !unsupported.is_empty() {
        return Err(wgpu::RequestDeviceError::from_message(format!(
            "Metal device does not support required features: {unsupported:?}",
        )));
    }
    let queue = device.newCommandQueue().ok_or_else(|| {
        wgpu::RequestDeviceError::from_message("Metal device could not create a command queue".into())
    })?;
    let event = device.newSharedEvent().ok_or_else(|| {
        wgpu::RequestDeviceError::from_message("Metal device does not support MTLSharedEvent".into())
    })?;
    #[cfg(debug_assertions)]
    {
        queue.setLabel(Some(&NSString::from_str("rune metal queue")));
        event.setLabel(Some(&NSString::from_str("rune metal event")));
    }
    let device_name = device.name().to_string();
    let timestamp_period = crate::query_check::timestamp_period_for_device(&device_name);
    let shared_textures = AtomicBool::new(crate::shared_texture::device_supports_shared_textures(
        caps.apple1,
        &device_name,
    ));
    let counter_caps = super::query::CounterCaps {
        timestamp_stage: caps.timestamp_query,
        blit_boundary: caps.timestamp_at_blit_boundary,
        draw_boundary: caps.timestamp_at_draw_boundary,
        dispatch_boundary: caps.timestamp_at_dispatch_boundary,
        statistic_set: caps.statistic_counter_set,
    };
    let hw_max_color = crate::features::max_color_attachments(caps);
    let max_color_attachments = desc.required_limits.max_color_attachments.min(hw_max_color);
    let apple4 = device.supportsFamily(MTLGPUFamily::Apple4);
    let apple7 = device.supportsFamily(MTLGPUFamily::Apple7);
    let hw_max_bytes = crate::features::max_color_attachment_bytes_per_sample(apple4, caps);
    let max_color_attachment_bytes_per_sample = desc
        .required_limits
        .max_color_attachment_bytes_per_sample
        .min(hw_max_bytes);
    let hw_max_array_elements = crate::binding_array::max_elements_per_shader_stage(apple4, caps);
    let hw_max_array_samplers = crate::binding_array::max_sampler_elements_per_shader_stage(apple7, caps);
    let binding_array_limits = crate::binding_array::BindingArrayLimits {
        max_elements_per_shader_stage: desc
            .required_limits
            .max_binding_array_elements_per_shader_stage
            .min(hw_max_array_elements),
        max_sampler_elements_per_shader_stage: desc
            .required_limits
            .max_binding_array_sampler_elements_per_shader_stage
            .min(hw_max_array_samplers),
    };
    let sample_counts = crate::features::SampleCounts {
        x2: device.supportsTextureSampleCount(2),
        x4: device.supportsTextureSampleCount(4),
        x8: device.supportsTextureSampleCount(8),
    };
    let hw_rq = crate::ray_query::adapter_limits(caps);
    let ray_query_limits = crate::ray_query::RayQueryLimits::clamp_for_device(
        desc.required_features,
        &desc.required_limits,
        hw_rq,
    );
    let supports_residency_set = probe_residency_set(&device);
    let supports_indirect = crate::features::supports_indirect_first_instance(caps);
    let msl = AtomicU16::new(crate::msl_version::encode_msl_version(caps.msl_version));
    let shared = Arc::new(Shared {
        queue,
        event,
        msl,
        builtin_disabled: AtomicBool::new(false),
        shared_textures,
        max_color_attachments: max_color_attachments as usize,
        max_color_attachment_bytes_per_sample,
        sample_counts,
        supports_indirect,
        device_features: desc.required_features,
        binding_array_limits,
        ray_query_limits,
        supports_residency_set,
        #[cfg(test)]
        force_legacy_residency: AtomicBool::new(false),
        counter_caps,
        timestamp_period,
        state: Mutex::new(State::default()),
        buffers: Arc::default(),
        bind_groups: Arc::default(),
        textures: Arc::default(),
        render_pipelines: Arc::default(),
        recording: AtomicUsize::new(0),
        blit_encoders: AtomicU64::new(0),
        has_spares: AtomicBool::new(false),
        spare_stores: Mutex::new(Vec::new()),
        zeros: OnceLock::new(),
        timestamp_scratch: OnceLock::new(),
        default_external_texture_params: OnceLock::new(),
        rt_zero_buffer: OnceLock::new(),
        default_depth_stencil: OnceLock::new(),
        builtin: Mutex::new(crate::builtin_lib::BuiltinLibState::Cold),
        lost: Mutex::new(Lost::default()),
        dispatch: Mutex::new(()),
        scopes: Mutex::new(ErrorScopes::default()),
        uncaptured: Mutex::new(None),
        #[cfg(test)]
        faults: AtomicU32::new(0),
        device,
    });
    let mut limits = desc.required_limits.clone();
    limits.max_color_attachments = max_color_attachments;
    limits.max_binding_array_elements_per_shader_stage = binding_array_limits.max_elements_per_shader_stage;
    limits.max_binding_array_sampler_elements_per_shader_stage = binding_array_limits.max_sampler_elements_per_shader_stage;
    limits.max_blas_primitive_count = ray_query_limits.max_blas_primitive_count;
    limits.max_blas_geometry_count = ray_query_limits.max_blas_geometry_count;
    limits.max_tlas_instance_count = ray_query_limits.max_tlas_instance_count;
    limits.max_acceleration_structures_per_shader_stage = ray_query_limits.max_acceleration_structures_per_shader_stage;
    limits.max_buffers_and_acceleration_structures_per_shader_stage = limits
        .max_buffers_and_acceleration_structures_per_shader_stage
        .min(crate::ray_query::MAX_BUFFERS_AND_ACCELERATION_STRUCTURES_PER_SHADER_STAGE);
    let device = MetalDevice { shared: shared.clone(), features: desc.required_features, limits };
    Ok((device, MetalQueue(shared)))
}

/// Maps a supported MSL `(major, minor)` tuple to its `MTLLanguageVersion` constant.
pub(super) fn metal_language_version(lang: (u8, u8)) -> MTLLanguageVersion {
    match lang {
        (4, 0) => MTLLanguageVersion::Version4_0,
        (3, 2) => MTLLanguageVersion::Version3_2,
        (3, 1) => MTLLanguageVersion::Version3_1,
        (3, 0) => MTLLanguageVersion::Version3_0,
        (2, 4) => MTLLanguageVersion::Version2_4,
        _ => MTLLanguageVersion::Version2_3,
    }
}

/// Initial MSL version for this OS and `device`. Metal 3+ GPUs use the full OS-matching
/// standard; legacy Metal 2 GPUs cap at MSL 3.1 (`crate::msl_version::select_msl_version`).
pub(super) fn msl_version(device: &ProtocolObject<dyn MTLDevice>) -> ((u8, u8), MTLLanguageVersion) {
    let mut buf = [0u8; 32];
    let mut len = buf.len();
    // SAFETY: sysctlbyname writes at most `len` bytes into `buf` and the length it wrote into `len`.
    let ok = unsafe { libc::sysctlbyname(c"kern.osproductversion".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } == 0;
    let version = if ok { String::from_utf8_lossy(&buf[..len.saturating_sub(1)]).into_owned() } else { String::new() };
    let major = crate::msl_version::parse_os_major(&version);
    #[cfg(not(target_os = "macos"))]
    let major = crate::msl_version::normalize_ios_major(major);
    let lang = crate::msl_version::select_msl_version(major, device.supportsFamily(MTLGPUFamily::Metal3));
    (lang, metal_language_version(lang))
}

impl MetalDevice {
    /// Releases the cached precompiled `builtin_native.metallib` `MTLLibrary` (`Loaded -> Cold`).
    pub(crate) fn drop_builtin_shader_library(&self) -> bool {
        self.shared.drop_builtin_shader_library()
    }
}

impl DeviceInterface for MetalDevice {
    fn features(&self) -> wgpu::Features { self.features }
    fn limits(&self) -> wgpu::Limits { self.limits.clone() }
    fn adapter_info(&self) -> wgpu::AdapterInfo { info(&self.shared.device) }
    fn create_shader_module(&self, desc: wgpu::ShaderModuleDescriptor<'_>, checks: wgpu::ShaderRuntimeChecks) -> DispatchShaderModule {
        DispatchShaderModule::custom(ShaderModule::new(&self.shared, desc, checks))
    }
    unsafe fn create_shader_module_passthrough(&self, desc: &wgpu::ShaderModuleDescriptorPassthrough<'_>) -> DispatchShaderModule {
        DispatchShaderModule::custom(ShaderModule::passthrough(&self.shared, desc))
    }
    fn create_bind_group_layout(&self, desc: &wgpu::BindGroupLayoutDescriptor<'_>) -> DispatchBindGroupLayout {
        DispatchBindGroupLayout::custom(BindGroupLayout::new(&self.shared, self.features, desc))
    }
    fn create_bind_group(&self, desc: &wgpu::BindGroupDescriptor<'_>) -> DispatchBindGroup {
        DispatchBindGroup::custom(BindGroup::new(&self.shared, desc, Live::new(&self.shared.bind_groups)))
    }
    fn create_pipeline_layout(&self, desc: &wgpu::PipelineLayoutDescriptor<'_>) -> DispatchPipelineLayout {
        DispatchPipelineLayout::custom(PipelineLayout::new(&self.shared, desc))
    }
    fn create_render_pipeline(&self, desc: &wgpu::RenderPipelineDescriptor<'_>) -> DispatchRenderPipeline {
        DispatchRenderPipeline::custom(super::pipeline::create(&self.shared, desc))
    }
    fn create_mesh_pipeline(&self, _: &wgpu::MeshPipelineDescriptor<'_>) -> DispatchRenderPipeline {
        super::unsupported!("mesh shaders")
    }
    fn create_compute_pipeline(&self, desc: &wgpu::ComputePipelineDescriptor<'_>) -> DispatchComputePipeline {
        DispatchComputePipeline::custom(super::compute::create(&self.shared, desc))
    }
    unsafe fn create_pipeline_cache(&self, desc: &wgpu::PipelineCacheDescriptor<'_>) -> DispatchPipelineCache {
        let (cache, refused) = PipelineCache::new(&self.shared.device, desc);
        if refused && !desc.fallback {
            let label = desc.label.unwrap_or("PipelineCache");
            self.shared.report(wgpu::ErrorFilter::Validation, format!("{label}: the data isn't a cache for this GPU and macOS build"));
        }
        DispatchPipelineCache::custom(cache)
    }
    fn create_buffer(&self, desc: &wgpu::BufferDescriptor<'_>) -> DispatchBuffer {
        DispatchBuffer::custom(MetalBuffer::new(&self.shared, desc.size, desc.usage, desc.label))
    }
    fn create_texture(&self, desc: &wgpu::TextureDescriptor<'_>) -> DispatchTexture {
        let texture = MetalTexture::new(&self.shared, self.features, desc);
        let raw = texture.raw.clone();
        if !raw.is_valid() {
            return DispatchTexture::custom(texture);
        }
        if raw.is_shared() {
            zero_shared_texture(&raw);
        } else if raw.is_lazy() {
            // Single-aspect 2D Private RENDER_ATTACHMENT textures clear lazily via render passes.
        } else if raw.format.is_depth_stencil_format()
            && raw.dimension == wgpu::TextureDimension::D2
        {
            let subs = (0..raw.layers).flat_map(|layer| {
                (0..raw.mips).map(move |mip| crate::lazy_init::Subresource { mip, layer })
            });
            self.shared.clear_subresources(&raw, subs);
        } else if raw.sample_count == 1 {
            let Some(zeros) = self.shared.zeros() else {
                drop(raw);
                return DispatchTexture::custom(MetalTexture::invalid(&self.shared, desc));
            };
            self.shared.upload("zero_texture", |blit| zero_texture(blit, zeros, &raw), [raw.clone() as _], None);
        }
        DispatchTexture::custom(texture)
    }
    fn create_external_texture(&self, desc: &wgpu::ExternalTextureDescriptor<'_>, planes: &[&wgpu::TextureView]) -> DispatchExternalTexture {
        DispatchExternalTexture::custom(super::external_texture::MetalExternalTexture::new(&self.shared, self.features, desc, planes))
    }
    fn create_blas(&self, desc: &wgpu::CreateBlasDescriptor<'_>, sizes: wgpu::BlasGeometrySizeDescriptors) -> (Option<u64>, DispatchBlas) {
        super::ray_query::create_blas(&self.shared, desc, sizes)
    }
    fn create_tlas(&self, desc: &wgpu::CreateTlasDescriptor<'_>) -> DispatchTlas {
        super::ray_query::create_tlas(&self.shared, desc)
    }
    fn create_sampler(&self, desc: &wgpu::SamplerDescriptor<'_>) -> DispatchSampler {
        DispatchSampler::custom(MetalSampler::new(&self.shared, desc))
    }
    fn create_query_set(&self, desc: &wgpu::QuerySetDescriptor<'_>) -> DispatchQuerySet {
        DispatchQuerySet::custom(super::query::QuerySet::new(&self.shared, desc))
    }
    fn create_command_encoder(&self, desc: &wgpu::CommandEncoderDescriptor<'_>) -> DispatchCommandEncoder {
        DispatchCommandEncoder::custom(MetalEncoder::new(self.shared.clone(), desc.label))
    }
    fn create_render_bundle_encoder(&self, desc: &wgpu::RenderBundleEncoderDescriptor<'_>) -> DispatchRenderBundleEncoder {
        DispatchRenderBundleEncoder::custom(super::bundle::MetalRenderBundleEncoder::create(&self.shared, desc))
    }
    fn set_device_lost_callback(&self, callback: BoxDeviceLostCallback) {
        let mut lost = self.shared.lost.lock();
        match lost.message.clone() {
            Some(message) => {
                let reason = lost.reason;
                drop(lost);
                callback(reason, message);
            }
            None => lost.callback = Some(callback),
        }
    }
    fn on_uncaptured_error(&self, handler: Arc<dyn wgpu::UncapturedErrorHandler>) { *self.shared.uncaptured.lock() = Some(Uncaptured(handler)); }
    fn push_error_scope(&self, filter: wgpu::ErrorFilter) -> u32 {
        let mut scopes = self.shared.scopes.lock();
        scopes.next = scopes.next.wrapping_add(1);
        let id = scopes.next;
        scopes.stack.push((id, std::thread::current().id(), filter, None));
        id
    }
    fn pop_error_scope(&self, index: u32) -> Pin<Box<dyn PopErrorScopeFuture>> {
        let error = {
            let mut scopes = self.shared.scopes.lock();
            scopes.stack.iter().rposition(|(id, _, _, _)| *id == index).and_then(|pos| scopes.stack.remove(pos).3)
        };
        Box::pin(ready(error))
    }
    unsafe fn start_graphics_debugger_capture(&self) {}
    unsafe fn stop_graphics_debugger_capture(&self) {}
    fn poll(&self, poll: wgpu::wgt::PollType<u64>) -> Result<wgpu::PollStatus, wgpu::PollError> { self.shared.poll(poll) }
    fn get_internal_counters(&self) -> wgpu::InternalCounters {
        let counters = wgpu::InternalCounters::default();
        counters.hal.buffers.set(self.shared.buffers.load(Ordering::Relaxed));
        counters.hal.bind_groups.set(self.shared.bind_groups.load(Ordering::Relaxed));
        counters.hal.textures.set(self.shared.textures.load(Ordering::Relaxed));
        counters.hal.render_pipelines.set(self.shared.render_pipelines.load(Ordering::Relaxed));
        counters
    }
    fn generate_allocator_report(&self) -> Option<wgpu::AllocatorReport> { None }
    fn destroy(&self) {
        self.shared.mark_lost(wgpu::DeviceLostReason::Destroyed, "Device was destroyed.".to_owned());
    }
}

//! The device: what it shares with its queue, and the resources it makes.

#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, AtomicU64, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicU32;

use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2_foundation::NSString;
use objc2_metal::{MTLArgumentBuffersTier, MTLCommandQueue, MTLDepthStencilDescriptor, MTLDepthStencilState, MTLDevice, MTLGPUFamily, MTLLanguageVersion, MTLLibrary, MTLSharedEvent};
use rune_core::sync::Mutex;
use wgpu::custom::*;

use super::encode::Zeros;
use super::submit::{Callback, State};
use super::{Obj, send_sync};

mod create;
mod interface;

pub(super) use create::new;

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
    #[cfg(feature = "metal-ray-query")]
    pub(crate) const ACCELERATION_STRUCTURE: u32 = 1 << 18;
    #[cfg(feature = "metal-ray-query")]
    pub(crate) const ACCEL_ENCODER: u32 = 1 << 19;
}

/// The device, its one queue, the event every command buffer signals on completion, and the
/// submission state behind it.
pub(crate) struct Shared {
    pub(crate) key: crate::types::DeviceKey,
    pub(crate) error_gen: AtomicU64,
    pub(crate) error_hub: Arc<crate::error_hub::ErrorHub>,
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
    /// Whether `device` and OS support 4-byte extended-range `BGR10_XR` / `BGR10_XR_sRGB`
    /// drawables and render targets (`MTLGPUFamily::Apple3+` on macOS 11+ / iOS 10+).
    pub(super) supports_bgr10_xr: bool,
    /// Features enabled when this device was requested (used by blit mipgen, bundle, binding-array, and query checks).
    pub(super) device_features: wgpu::Features,
    /// Active per-device binding-array limits clamped to hardware capabilities.
    pub(super) binding_array_limits: crate::binding_array::BindingArrayLimits,
    /// Active per-device ray-query / acceleration-structure limits clamped to hardware capabilities.
    pub(super) ray_query_limits: crate::ray_query::RayQueryLimits,
    /// Whether this OS and device support `MTLResidencySet` (macOS 15+ / iOS 18+).
    #[cfg(feature = "metal-ray-query")]
    supports_residency_set: bool,
    #[cfg(all(test, feature = "metal-ray-query"))]
    force_legacy_residency: AtomicBool,
    /// Hardware counter-sampling points probed from `device`.
    pub(super) counter_caps: super::query::CounterCaps,
    /// Nanoseconds per timestamp counter tick (`83.333` on Intel Macs, `1.0` elsewhere).
    pub(super) timestamp_period: f32,
    pub(super) state: Mutex<State>,
    /// Bounded steady-frame submission recycling pool (strict leaf lock).
    pub(super) pool: super::pool::SubmitPool,
    /// Buffers alive, for `Device::get_internal_counters`.
    pub(super) buffers: Arc<AtomicIsize>,
    /// Bind groups, textures, and render pipelines alive, likewise.
    pub(super) bind_groups: Arc<AtomicIsize>,
    pub(super) textures: Arc<AtomicIsize>,
    pub(super) render_pipelines: Arc<AtomicIsize>,
    /// Encoders that made a command buffer not yet submitted or dropped. While none has, every
    /// recorded command that reads a buffer's storage was submitted.
    pub(super) recording: AtomicUsize,
    /// `MTLBlitCommandEncoder` instances created on this device.
    pub(super) blit_encoders: AtomicU64,
    /// Per-subresource CPU `zero_shared_subresource` invocations on this device (test hook).
    pub(super) shared_texture_zeros: AtomicU64,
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
    #[cfg(feature = "metal-ray-query")]
    rt_zero_buffer: OnceLock<Arc<super::resource::BufferRaw>>,
    /// Default depth-stencil state (compare `Always`, writes off, stencil off), bound when
    /// resetting a render pass instead of passing `nil` to `setDepthStencilState:`.
    default_depth_stencil: OnceLock<Obj<dyn MTLDepthStencilState>>,
    /// Rune's precompiled pipelines, loaded lazily and released on shader-module trim.
    pub(super) builtin: Mutex<crate::builtin_lib::BuiltinLibSet<Obj<dyn MTLLibrary>>>,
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
        let Some((_, _, _, slot)) = scopes.stack.iter_mut().rfind(|(_, thread, kind, _)| *thread == tid && *kind == filter) else {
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
            if let Some((_, _, _, slot)) = scopes.stack.iter_mut().rfind(|(_, thread, kind, _)| *thread == tid && *kind == filter) {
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
        self.error_gen.fetch_add(1, Ordering::AcqRel);
        if self.capture_error(filter, message.clone()) { return }
        let hub_err = match filter {
            wgpu::ErrorFilter::Validation => crate::types::Error::Validation {
                source: Box::new(std::io::Error::other(message.clone())),
                description: message.clone(),
            },
            wgpu::ErrorFilter::OutOfMemory => crate::types::Error::OutOfMemory {
                source: Box::new(std::io::Error::other(message.clone())),
            },
            wgpu::ErrorFilter::Internal => crate::types::Error::Internal {
                source: Box::new(std::io::Error::other(message.clone())),
                description: message.clone(),
            },
        };
        if self.error_hub.try_capture_or_dispatch(hub_err) { return }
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
        self.error_gen.fetch_add(1, Ordering::AcqRel);
        lost.reason = reason;
        lost.message = Some(message.clone());
        let hub_reason = match reason {
            wgpu::DeviceLostReason::Destroyed => crate::types::DeviceLostReason::Destroyed,
            wgpu::DeviceLostReason::Unknown => crate::types::DeviceLostReason::Unknown,
        };
        let hub = Arc::clone(&self.error_hub);
        let hub_msg = message.clone();
        // P1-6: enqueue ErrorHub device-lost delivery at priority 0 so hardware loss during
        // command-buffer retirement (`pop_completed`) fires `ErrorHub` strictly outside locks.
        st.callbacks.push_front((0, Callback::Done(Box::new(move || {
            hub.mark_lost_now(hub_reason, hub_msg);
        }))));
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
    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) fn lower_msl_lang(&self, lang: (u8, u8)) {
        let encoded = crate::msl_version::encode_msl_version(lang);
        let prev = self.msl.fetch_min(encoded, Ordering::Relaxed);
        if prev > encoded {
            let prev_lang = crate::msl_version::decode_msl_version(prev);
            let msg = format!(
                "Metal compiler rejected MSL {}.{}; downgraded to MSL {}.{}",
                prev_lang.0, prev_lang.1, lang.0, lang.1,
            );
            eprintln!("rune-gpu: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Shader,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
                None,
                &msg,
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
        super::builtin::disable_library(self);
    }

    /// Releases the cached precompiled `builtin_native.metallib` `MTLLibrary` (`Loaded -> Cold`).
    pub(super) fn drop_builtin_shader_library(&self) -> bool {
        super::builtin::drop_library(self)
    }

    /// O(1) driver-reported total bytes currently allocated by this `MTLDevice`
    /// (`-[MTLDevice currentAllocatedSize]`), or `None` on OS versions without the selector.
    pub(crate) fn current_allocated_size(&self) -> Option<u64> {
        let raw: &ProtocolObject<dyn MTLDevice> = &self.device;
        (objc2::available!(macos = 10.13, ios = 11.0, tvos = 11.0, visionos = 1.0)
            && device_class_responds_to(raw, objc2::sel!(currentAllocatedSize)))
        .then(|| raw.currentAllocatedSize() as u64)
    }

    /// Whether sampled textures on this device use `MTLStorageMode::Shared`.
    pub(super) fn shared_textures(&self) -> bool {
        self.shared_textures.load(Ordering::Relaxed)
    }

    /// Overrides `shared_textures` in tests so both the Shared (`replaceRegion`) and Private
    /// (staged blit) paths are exercised on every `Apple1`-capable Mac host.
    pub(super) fn set_shared_textures(&self, on: bool) {
        self.shared_textures.store(on, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn note_shared_texture_zero(&self) {
        self.shared_texture_zeros.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn shared_texture_zeros(&self) -> u64 {
        self.shared_texture_zeros.load(Ordering::Relaxed)
    }

    /// Whether BLAS residency uses `MTLResidencySet` (macOS 15+ / iOS 18+) vs legacy `useResource`.
    #[cfg(feature = "metal-ray-query")]
    pub(super) fn use_residency_set(&self) -> bool {
        #[cfg(test)]
        if self.force_legacy_residency.load(Ordering::Relaxed) {
            return false;
        }
        self.supports_residency_set
    }

    /// Forces the macOS 13–14 `useResource` fallback path in tests on macOS 15+ hosts.
    #[cfg(all(test, feature = "metal-ray-query"))]
    pub(super) fn set_force_legacy_residency(&self, force: bool) {
        self.force_legacy_residency.store(force, Ordering::Relaxed);
    }

    /// Lazy 64-byte shared zero buffer for acceleration-structure size queries and empty TLAS builds.
    #[cfg(feature = "metal-ray-query")]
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

pub(crate) struct MetalDevice {
    pub(crate) shared: Arc<Shared>,
    pub(super) features: wgpu::Features,
    pub(super) limits: wgpu::Limits,
}
super::shader::debug_stub!(Shared, MetalDevice);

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

/// Probes whether `obj` (an `MTLDevice` Objective-C object) exposes `MTLBinaryArchive` and a valid
/// non-empty `-[MTLDevice architecture].name` (macOS 13+ / iOS 16+ / tvOS 16+ / visionOS 1+).
///
/// Fails closed (`Some(false)`) whenever the OS is below macOS 13 / iOS 16 / tvOS 16 / visionOS 1,
/// `newBinaryArchiveWithDescriptor:error:` is unavailable, `-[MTLDevice architecture]` is absent or
/// returns `nil`, or `-[MTLArchitecture name]` is absent, `nil`, or empty (some Intel and
/// paravirtualized macOS devices otherwise abort inside
/// `+[MTLLoader sliceIDForDevice:legacyDriverVersion:airntDriverVersion:]`).
///
/// # Safety
///
/// `obj` must implement `MTLDevice`-compatible Objective-C getter signatures for any selectors it
/// responds to:
/// - `-[obj architecture]` must take no arguments and return an autoreleased Objective-C object
///   pointer (or `nil`).
/// - If that returned object responds to `name`, `-[arch name]` must take no arguments and return
///   an autoreleased `NSString *` (or `nil`).
pub(super) unsafe fn probe_binary_archive_obj(obj: &AnyObject) -> Option<bool> {
    let cls = AnyObject::class(obj);
    if !(objc2::available!(macos = 13.0, ios = 16.0, tvos = 16.0, visionos = 1.0)
        && cls.responds_to(objc2::sel!(newBinaryArchiveWithDescriptor:error:))
        && cls.responds_to(objc2::sel!(architecture)))
    {
        return Some(false);
    }
    let has_valid_architecture = objc2::rc::autoreleasepool(|_| {
        // SAFETY: Caller guarantees `obj` implements `MTLDevice`-compatible `architecture` when
        // present, and `cls.responds_to(sel!(architecture))` verified the selector exists on
        // `obj`'s class. `-[MTLDevice architecture]` takes no arguments and returns an autoreleased
        // `MTLArchitecture *` that may be `nil` at runtime despite SDK nonnull annotations.
        let arch: Option<objc2::rc::Retained<AnyObject>> =
            unsafe { objc2::msg_send![obj, architecture] };
        let Some(arch) = arch else {
            return false;
        };
        if !AnyObject::class(&arch).responds_to(objc2::sel!(name)) {
            return false;
        }
        // SAFETY: Caller guarantees the returned architecture object implements `MTLArchitecture`-
        // compatible `name` when present, and `AnyObject::class(&arch).responds_to(sel!(name))`
        // verified `name` exists on `arch`. `-[MTLArchitecture name]` takes no arguments and
        // returns an autoreleased `NSString *` that may be `nil` or empty on unsupported devices.
        let name: Option<objc2::rc::Retained<NSString>> =
            unsafe { objc2::msg_send![&*arch, name] };
        name.is_some_and(|n| !n.is_empty())
    });
    Some(has_valid_architecture)
}

/// Probes whether `raw` can safely create an `MTLBinaryArchive` (`Features::PIPELINE_CACHE`).
///
/// Requires an Apple-family GPU (`MTLGPUFamily::Apple1`, excluding Intel/AMD Macs and Intel macOS
/// VMs), rejects paravirtualized GPUs (`Apple Paravirtual device` on both Intel and Apple Silicon
/// VMs), and validates the Objective-C binary-archive and architecture selectors via
/// [`probe_binary_archive_obj`].
pub(super) fn probe_binary_archive(raw: &ProtocolObject<dyn MTLDevice>) -> Option<bool> {
    if !raw.supportsFamily(MTLGPUFamily::Apple1) {
        return Some(false);
    }
    let is_paravirtual = objc2::rc::autoreleasepool(|_| {
        crate::features::is_paravirtual_metal_device_name(&raw.name().to_string())
    });
    if is_paravirtual {
        return Some(false);
    }
    // SAFETY: `raw` is a typed `MTLDevice` protocol object, so `-[MTLDevice architecture]` (when
    // present) returns an autoreleased `MTLArchitecture *` (or `nil`) whose `-[MTLArchitecture name]`
    // returns an autoreleased `NSString *` (or `nil`).
    unsafe { probe_binary_archive_obj(raw.as_ref()) }
}

/// Whether `raw` can safely back a `PipelineCache` with an `MTLBinaryArchive`.
pub(super) fn supports_binary_archive(raw: &ProtocolObject<dyn MTLDevice>) -> bool {
    raw.supportsFamily(MTLGPUFamily::Apple1) && matches!(probe_binary_archive(raw), Some(true))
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
#[cfg(feature = "metal-ray-query")]
pub(super) fn probe_residency_set(raw: &ProtocolObject<dyn MTLDevice>) -> bool {
    objc2::available!(macos = 15.0, ios = 18.0, tvos = 18.0, visionos = 2.0)
        && device_class_responds_to(raw, objc2::sel!(newResidencySetWithDescriptor:error:))
}

/// Probes the hardware and MSL capabilities of `device`.
pub(super) fn capabilities(device: &Obj<dyn MTLDevice>) -> crate::features::MetalCapabilities {
    let raw = &**device;
    let float32_filtering = probe_float32_filtering(raw);
    let bc_texture_compression = probe_bc_texture_compression(raw);
    let binary_archive = probe_binary_archive(raw);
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
        binary_archive,
        argument_buffers_tier2,
        supports_raytracing,
        msl_version: msl_version(raw).0,
    }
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
    let major = procwatch::os_version()
        .and_then(procwatch::OsVersion::major)
        .unwrap_or(0);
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

    /// O(1) driver-reported total bytes currently allocated by this `MTLDevice`
    /// (`-[MTLDevice currentAllocatedSize]`), or `None` on OS versions without the selector.
    pub(crate) fn current_allocated_size(&self) -> Option<u64> {
        self.shared.current_allocated_size()
    }
}

#[cfg(not(feature = "metal-ray-query"))]
pub(super) struct InvalidBlas {
    shared: Weak<Shared>,
    label: Box<str>,
}

#[cfg(not(feature = "metal-ray-query"))]
pub(super) struct InvalidTlas;

#[cfg(not(feature = "metal-ray-query"))]
super::shader::debug_stub!(InvalidBlas, InvalidTlas);

#[cfg(not(feature = "metal-ray-query"))]
impl wgpu::custom::BlasInterface for InvalidBlas {
    fn prepare_compact_async(&self, callback: wgpu::custom::BlasCompactCallback) {
        if let Some(shared) = self.shared.upgrade() {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{}: cannot prepare invalid BLAS for compaction", self.label),
            );
        }
        callback(Err(wgpu::BlasAsyncError));
    }

    fn ready_for_compaction(&self) -> bool {
        false
    }
}

#[cfg(not(feature = "metal-ray-query"))]
impl wgpu::custom::TlasInterface for InvalidTlas {}

#[cfg(not(feature = "metal-ray-query"))]
pub(super) fn invalid_blas(shared: &Arc<Shared>, label: &str) -> wgpu::custom::DispatchBlas {
    wgpu::custom::DispatchBlas::custom(InvalidBlas {
        shared: Arc::downgrade(shared),
        label: Box::from(label),
    })
}
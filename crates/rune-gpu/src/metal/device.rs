//! The device: what it shares with its queue, and the resources it makes.

#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, AtomicU64, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicU32;

use rune_objc::metal::{MTLArgumentBuffersTier, MTLCommandQueue, MTLDepthStencilDescriptor, MTLDepthStencilState, MTLDevice, MTLGPUFamily, MTLLanguageVersion, MTLLibrary, MTLSharedEvent};
use rune_objc::{AnyObject, NSString, Retained, Sel, autoreleasepool, msg_send, sel};
use rune_core::sync::Mutex;

use super::encode::Zeros;
use super::submit::{Callback, State};
use super::{Obj, send_sync};

mod create;

pub(super) use create::{new, new_with_queue};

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
}

/// The device, its one queue, the event every command buffer signals on completion, and the
/// submission state behind it.
pub(crate) struct Shared {
    pub(crate) key: crate::types::DeviceKey,
    pub(crate) error_gen: AtomicU64,
    pub(crate) error_hub: Arc<crate::error_hub::ErrorHub>,
    pub(super) device: Obj<MTLDevice>,
    pub(super) queue: Obj<MTLCommandQueue>,
    pub(super) event: Obj<MTLSharedEvent>,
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
    /// Minimum byte alignment for uniform buffer offsets (at least 256 on Metal).
    pub(super) min_uniform_buffer_offset_alignment: u32,
    /// Minimum byte alignment for storage buffer offsets (at least 256 on Metal).
    pub(super) min_storage_buffer_offset_alignment: u32,
    /// Supported MSAA texture sample counts probed from `device`.
    pub(super) sample_counts: crate::features::SampleCounts,
    /// Whether `device` supports native indirect draw/dispatch argument buffers (`Apple3+`, `Mac2`, or `Metal3`).
    pub(super) supports_indirect: bool,
    /// Active per-device maximum compute workgroups per dispatch dimension.
    pub(super) max_compute_workgroups_per_dimension: u32,
    /// Whether `device` and OS support 4-byte extended-range `BGR10_XR` / `BGR10_XR_sRGB`
    /// drawables and render targets (`MTLGPUFamily::Apple3+` on macOS 11+ / iOS 10+).
    pub(super) supports_bgr10_xr: bool,
    /// Features enabled when this device was requested (used by blit mipgen, bundle, binding-array, and query checks).
    pub(super) device_features: crate::types::Features,
    /// Hardware counter-sampling points probed from `device`.
    pub(super) counter_caps: super::query::CounterCaps,
    /// Nanoseconds per timestamp counter tick (`83.333` on Intel Macs, `1.0` elsewhere).
    pub(super) timestamp_period: f32,
    pub(super) state: Mutex<State>,
    /// Bounded steady-frame submission recycling pool (strict leaf lock).
    pub(super) pool: super::pool::SubmitPool,
    /// Deferred idle-trim coordination and process-global `rest_hooks` registration slot.
    pub(super) trim: super::trim::TrimState,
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
    /// Default depth-stencil state (compare `Always`, writes off, stencil off), bound when
    /// resetting a render pass instead of passing `nil` to `setDepthStencilState:`.
    default_depth_stencil: OnceLock<Obj<MTLDepthStencilState>>,
    /// Rune's precompiled pipelines, loaded lazily and released on shader-module trim.
    pub(super) builtin: Mutex<crate::builtin_lib::BuiltinLibSet<Obj<MTLLibrary>>>,
    /// Bounded per-device LRU cache of runtime-compiled WGSL-to-MSL stages.
    pub(super) stage_cache: Mutex<super::shader::StageCache>,
    /// Whether the GPU stopped running this queue's work, and who hears it.
    pub(super) lost: Mutex<Lost>,
    /// Tracks the active single-threaded callback dispatch turn so concurrent `PollType::Wait`
    /// callers wait until callbacks through their target serial finish running outside locks.
    pub(super) callback_retires: crate::retire::CallbackRetireTracker,
    /// Active `Device::push_error_scope` stack for capturing shader and pipeline errors.
    pub(super) scopes: Mutex<ErrorScopes>,
    /// `Device::on_uncaptured_error`'s handler: errors no scope captured go to it (`report`).
    uncaptured: Mutex<Option<Uncaptured>>,
    #[cfg(test)]
    faults: AtomicU32,
}

#[derive(Clone)]
struct Uncaptured(Arc<dyn crate::error_hub::UncapturedErrorHandler>);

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
    stack: Vec<(u32, std::thread::ThreadId, crate::types::ErrorFilter, Option<crate::types::Error>)>,
}

impl std::fmt::Debug for ErrorScopes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErrorScopes").field("depth", &self.stack.len()).finish()
    }
}

/// The device's loss (`Device::set_device_lost_callback`), reported either through a failed
/// command buffer (`submit::failed`) or an explicit `Device::destroy`.
pub(super) struct Lost {
    pub(super) reason: crate::types::DeviceLostReason,
    pub(super) message: Option<String>,
    pub(super) callback: Option<super::submit::BoxDeviceLostCallback>,
}

impl Default for Lost {
    fn default() -> Self {
        Self { reason: crate::types::DeviceLostReason::Unknown, message: None, callback: None }
    }
}

impl std::fmt::Debug for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lost").field("reason", &self.reason).field("message", &self.message).finish_non_exhaustive()
    }
}

fn error(filter: crate::types::ErrorFilter, message: String) -> crate::types::Error {
    let source = Box::new(std::io::Error::other(message.clone()));
    match filter {
        crate::types::ErrorFilter::Validation => crate::types::Error::Validation { source, description: message },
        crate::types::ErrorFilter::OutOfMemory => crate::types::Error::OutOfMemory { source },
        crate::types::ErrorFilter::Internal => crate::types::Error::Internal { source, description: message },
    }
}

impl Shared {
    /// Records an error of `filter` into the current thread's innermost matching error scope,
    /// returning `true` when a scope captured it and `false` when no matching scope is active.
    pub(super) fn capture_error(&self, filter: crate::types::ErrorFilter, message: String) -> bool {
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
        for filter in [crate::types::ErrorFilter::Validation, crate::types::ErrorFilter::OutOfMemory, crate::types::ErrorFilter::Internal] {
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
    pub(super) fn report(&self, filter: crate::types::ErrorFilter, message: String) {
        self.error_gen.fetch_add(1, Ordering::AcqRel);
        if self.capture_error(filter, message.clone()) { return }
        let hub_err = match filter {
            crate::types::ErrorFilter::Validation => crate::types::Error::Validation {
                source: Box::new(std::io::Error::other(message.clone())),
                description: message.clone(),
            },
            crate::types::ErrorFilter::OutOfMemory => crate::types::Error::OutOfMemory {
                source: Box::new(std::io::Error::other(message.clone())),
            },
            crate::types::ErrorFilter::Internal => crate::types::Error::Internal {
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
    pub(super) fn record_lost(&self, st: &mut State, reason: crate::types::DeviceLostReason, message: String) -> bool {
        let mut lost = self.lost.lock();
        if lost.message.is_some() { return false }
        self.error_gen.fetch_add(1, Ordering::AcqRel);
        lost.reason = reason;
        lost.message = Some(message.clone());
        let hub_reason = reason;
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
    pub(super) fn mark_lost(&self, reason: crate::types::DeviceLostReason, message: String) {
        {
            let mut st = self.state.lock();
            if !self.record_lost(&mut st, reason, message) { return }
        }
        self.dispatch();
    }

    /// A cached default `MTLDepthStencilState` (compare `Always`, depth writes off, no stencil)
    /// for resetting a render encoder without passing `nil` to `setDepthStencilState:`. Reports
    /// `OutOfMemory` and returns `None` if Metal refuses allocation, retrying on later calls.
    pub(super) fn default_depth_stencil(&self) -> Option<&MTLDepthStencilState> {
        if let Some(state) = self.default_depth_stencil.get() {
            return Some(state);
        }
        #[cfg(test)]
        if self.take_fault(fault::DEPTH_STENCIL) {
            self.report(crate::types::ErrorFilter::OutOfMemory, "Metal could not create default depth stencil state".to_owned());
            return None;
        }
        let desc = MTLDepthStencilDescriptor::new();
        let Some(state) = self.device.new_depth_stencil_state(&desc) else {
            self.report(crate::types::ErrorFilter::OutOfMemory, "Metal could not create default depth stencil state".to_owned());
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
            self.report(crate::types::ErrorFilter::OutOfMemory, "Metal could not create texture zero-fill buffer".to_owned());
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
                crate::types::ErrorFilter::OutOfMemory,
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
                crate::types::ErrorFilter::OutOfMemory,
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
            rune_core::eprintln_lossy!("rune-gpu: {msg}");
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
        let raw: &MTLDevice = &self.device;
        (super::os_at_least((10, 13, 0), (11, 0, 0), (11, 0, 0), (1, 0, 0))
            && device_class_responds_to(raw, sel!(currentAllocatedSize)))
        .then(|| raw.current_allocated_size() as u64)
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


    /// The device is lost, and its callback hears it once (a command buffer's failure does it
    /// under the state lock: `submit::Shared::pop_completed`).
    #[cfg(test)]
    pub(super) fn lose(&self, message: String) {
        self.mark_lost(crate::types::DeviceLostReason::Unknown, message);
    }

    #[cfg(test)]
    pub(super) fn set_faults(&self, mask: u32) {
        self.faults.store(mask, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn take_fault(&self, bit: u32) -> bool {
        self.faults.fetch_and(!bit, Ordering::Relaxed) & bit != 0
    }

    #[cfg(test)]
    pub(in crate::metal) fn stage_cache_stats(&self) -> (u64, u64, usize) {
        self.stage_cache.lock().stats()
    }
}

pub(crate) struct MetalDevice {
    pub(crate) shared: Arc<Shared>,
    pub(super) features: crate::types::Features,
    pub(super) limits: crate::types::Limits,
}
super::shader::debug_stub!(Shared, MetalDevice);

fn device_class_responds_to(device: &MTLDevice, sel: Sel) -> bool {
    super::responds_to(device.as_any_object(), sel)
}

/// Queries `-[MTLDevice supports32BitFloatFiltering]` when the OS and device class expose it.
pub(super) fn probe_float32_filtering(raw: &MTLDevice) -> Option<bool> {
    (super::os_at_least((11, 0, 0), (14, 0, 0), (16, 0, 0), (1, 0, 0))
        && device_class_responds_to(raw, sel!(supports32BitFloatFiltering)))
        .then(|| raw.supports_32bit_float_filtering())
}

/// Queries `-[MTLDevice supportsBCTextureCompression]` when the OS and device class expose it.
pub(super) fn probe_bc_texture_compression(raw: &MTLDevice) -> Option<bool> {
    (super::os_at_least((11, 0, 0), (16, 4, 0), (16, 4, 0), (1, 0, 0))
        && device_class_responds_to(raw, sel!(supportsBCTextureCompression)))
        .then(|| raw.supports_bc_texture_compression())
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
    if !(super::os_at_least((13, 0, 0), (16, 0, 0), (16, 0, 0), (1, 0, 0))
        && super::responds_to(obj, sel!(newBinaryArchiveWithDescriptor:error:))
        && super::responds_to(obj, sel!(architecture)))
    {
        return Some(false);
    }
    let has_valid_architecture = autoreleasepool(|| {
        // SAFETY: Caller guarantees `obj` implements `MTLDevice`-compatible `architecture` when
        // present, and `responds_to` verified the selector exists. `-[MTLDevice architecture]`
        // returns an autoreleased nullable `MTLArchitecture *`.
        let arch_raw: *mut AnyObject = unsafe { msg_send![obj, architecture] };
        // SAFETY: `arch_raw` is null or a valid Objective-C object retained here.
        let Some(arch) = (unsafe { Retained::retain_raw(arch_raw) }) else {
            return false;
        };
        if !super::responds_to(&arch, sel!(name)) {
            return false;
        }
        // SAFETY: Caller guarantees the returned architecture object implements `name` returning
        // an autoreleased nullable `NSString *`, and `responds_to` verified the selector exists.
        let name_raw: *const AnyObject = unsafe { msg_send![&*arch, name] };
        // SAFETY: `name_raw` is null or a valid toll-free bridged `NSString *`.
        let name = unsafe { NSString::retain_ptr(name_raw) };
        name.is_some_and(|n| n.as_cf().utf16_len() > 0)
    });
    Some(has_valid_architecture)
}

/// Probes whether `raw` can safely create an `MTLBinaryArchive` (`Features::PIPELINE_CACHE`).
///
/// Requires an Apple-family GPU (`MTLGPUFamily::Apple1`, excluding Intel/AMD Macs and Intel macOS
/// VMs), rejects paravirtualized GPUs (`Apple Paravirtual device` on both Intel and Apple Silicon
/// VMs), and validates the Objective-C binary-archive and architecture selectors via
/// [`probe_binary_archive_obj`].
pub(super) fn probe_binary_archive(raw: &MTLDevice) -> Option<bool> {
    if !raw.supports_family(MTLGPUFamily::Apple1) {
        return Some(false);
    }
    let is_paravirtual = autoreleasepool(|| {
        crate::features::is_paravirtual_metal_device_name(&raw.name().to_string())
    });
    if is_paravirtual {
        return Some(false);
    }
    // SAFETY: `raw` is a typed `MTLDevice` protocol object, so `-[MTLDevice architecture]` (when
    // present) returns an autoreleased `MTLArchitecture *` (or `nil`) whose `-[MTLArchitecture name]`
    // returns an autoreleased `NSString *` (or `nil`).
    unsafe { probe_binary_archive_obj(raw.as_any_object()) }
}

/// Whether `raw` can safely back a `PipelineCache` with an `MTLBinaryArchive`.
pub(super) fn supports_binary_archive(raw: &MTLDevice) -> bool {
    raw.supports_family(MTLGPUFamily::Apple1) && matches!(probe_binary_archive(raw), Some(true))
}

/// Queries whether `-[MTLDevice argumentBuffersSupport]` reports Tier 2 or higher.
pub(super) fn probe_argument_buffers_tier2(raw: &MTLDevice) -> bool {
    super::os_at_least((10, 13, 0), (11, 0, 0), (11, 0, 0), (1, 0, 0))
        && device_class_responds_to(raw, sel!(argumentBuffersSupport))
        && raw.argument_buffers_support() >= MTLArgumentBuffersTier::Tier2
}

/// Queries whether both `supportsRaytracing` and `supportsRaytracingFromRender` are true.
pub(super) fn probe_raytracing(raw: &MTLDevice) -> bool {
    super::os_at_least((12, 0, 0), (15, 0, 0), (16, 0, 0), (1, 0, 0))
        && device_class_responds_to(raw, sel!(supportsRaytracing))
        && raw.supports_raytracing()
        && device_class_responds_to(raw, sel!(supportsRaytracingFromRender))
        && raw.supports_raytracing_from_render()
}


/// Maximum number of `MTLDevice` probe entries retained in `DEVICE_PROBES` (~512 B total) so
/// repeated eGPU hotplugs cannot grow the process-lifetime cache without bound.
pub(super) const MAX_DEVICE_PROBES: usize = 16;

/// Cached per-`MTLDevice::registryID` capability snapshot plus positive-only `MTLSharedEvent`
/// confirmation (`false` = unknown or unconfirmed, `true` = confirmed supported).
///
/// `MTLSharedEvent` availability is intentionally never negative-cached because
/// `-[MTLDevice newSharedEvent]` allocates an object and can fail transiently, matching the
/// positive-only Metal device cache policy in `rune-host`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DeviceProbe {
    pub(super) capabilities: crate::features::MetalCapabilities,
    pub(super) has_shared_event: bool,
}

static DEVICE_PROBES: Mutex<Vec<(u64, DeviceProbe)>> = Mutex::new(Vec::new());

fn upsert_probe(
    guard: &mut Vec<(u64, DeviceProbe)>,
    registry_id: u64,
    capabilities: crate::features::MetalCapabilities,
    has_shared_event: bool,
) -> DeviceProbe {
    if let Some((_, existing)) = guard.iter_mut().find(|(id, _)| *id == registry_id) {
        // Monotonic promotion so a concurrent `true` never loses to an earlier `false`.
        existing.has_shared_event |= has_shared_event;
        return *existing;
    }
    if guard.len() >= MAX_DEVICE_PROBES {
        guard.remove(0);
    }
    let entry = DeviceProbe { capabilities, has_shared_event };
    guard.push((registry_id, entry));
    entry
}

fn device_probe_cached_with<FShared: FnOnce() -> bool>(
    cache: &Mutex<Vec<(u64, DeviceProbe)>>,
    registry_id: u64,
    probe_caps: impl FnOnce() -> crate::features::MetalCapabilities,
    probe_shared: Option<FShared>,
) -> DeviceProbe {
    let cached = cache
        .lock()
        .iter()
        .find_map(|&(id, entry)| (id == registry_id).then_some(entry));
    if let Some(entry) = cached
        && (entry.has_shared_event || probe_shared.is_none())
    {
        return entry;
    }
    let capabilities = match cached {
        Some(entry) => entry.capabilities,
        None => probe_caps(),
    };
    let shared_now = probe_shared.is_some_and(|check| check());
    if let Some(entry) = cached
        && !shared_now
    {
        return entry;
    }
    let mut guard = cache.lock();
    upsert_probe(&mut guard, registry_id, capabilities, shared_now)
}

/// Resolves cached `capabilities` for `registry_id` in `cache`, running `probe_caps` strictly
/// outside the mutex on a miss without probing `MTLSharedEvent`.
pub(super) fn device_capabilities_cached(
    cache: &Mutex<Vec<(u64, DeviceProbe)>>,
    registry_id: u64,
    probe_caps: impl FnOnce() -> crate::features::MetalCapabilities,
) -> crate::features::MetalCapabilities {
    device_probe_cached_with(cache, registry_id, probe_caps, None::<fn() -> bool>).capabilities
}

/// Resolves cached `capabilities` and positive-only `has_shared_event` for `registry_id` in
/// `cache`, running any uncached probe closure strictly outside the mutex.
pub(super) fn device_probe_cached(
    cache: &Mutex<Vec<(u64, DeviceProbe)>>,
    registry_id: u64,
    probe_caps: impl FnOnce() -> crate::features::MetalCapabilities,
    probe_shared: impl FnOnce() -> bool,
) -> DeviceProbe {
    device_probe_cached_with(cache, registry_id, probe_caps, Some(probe_shared))
}

/// Returns cached `capabilities` and positive-only `MTLSharedEvent` availability for `raw`, keyed
/// by `MTLDevice::registryID`.
///
/// Uncached probes run outside `DEVICE_PROBES` inside an `autoreleasepool` so temporary
/// `counterSets`, `NSString`, and `MTLSharedEvent` probe objects drain immediately. Only confirmed
/// `true` results are cached; `false` is re-probed on later calls while `capabilities` stays cached.
pub(super) fn probe(raw: &MTLDevice) -> DeviceProbe {
    device_probe_cached(
        &DEVICE_PROBES,
        raw.registry_id(),
        || autoreleasepool(|| capabilities_uncached(raw)),
        || autoreleasepool(|| raw.new_shared_event().is_some()),
    )
}

/// Returns the cached hardware and MSL capabilities of `device` without allocating a probe
/// `MTLSharedEvent`.
pub(super) fn capabilities(device: &Obj<MTLDevice>) -> crate::features::MetalCapabilities {
    device_capabilities_cached(&DEVICE_PROBES, device.registry_id(), || {
        autoreleasepool(|| capabilities_uncached(device))
    })
}

fn capabilities_uncached(raw: &MTLDevice) -> crate::features::MetalCapabilities {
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
        apple1: raw.supports_family(MTLGPUFamily::Apple1),
        apple2: raw.supports_family(MTLGPUFamily::Apple2),
        apple3: raw.supports_family(MTLGPUFamily::Apple3),
        apple6: raw.supports_family(MTLGPUFamily::Apple6),
        apple7: raw.supports_family(MTLGPUFamily::Apple7),
        apple9: raw.supports_family(MTLGPUFamily::Apple9),
        mac2: raw.supports_family(MTLGPUFamily::Mac2),
        metal3: raw.supports_family(MTLGPUFamily::Metal3),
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
pub(super) fn msl_version(device: &MTLDevice) -> ((u8, u8), MTLLanguageVersion) {
    let major = procwatch::os_version()
        .and_then(procwatch::OsVersion::major)
        .unwrap_or(0);
    #[cfg(not(target_os = "macos"))]
    let major = crate::msl_version::normalize_ios_major(major);
    let lang = crate::msl_version::select_msl_version(major, device.supports_family(MTLGPUFamily::Metal3));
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

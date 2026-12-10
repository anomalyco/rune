//! Device loss: the callback that tells Rune a device went away, and what a surface does about
//! it (`window/host/create.rs::Host::reattach`). wgpu reports a dead device only through
//! `Device::set_device_lost_callback`; `Surface::configure`'s `DeviceLost` is dropped, so a lost
//! device would otherwise surface as a panic on the surface's next drawable.
//!
//! The native Metal backend (`gpu/metal/device.rs`) reports both failed command buffers and
//! `Device::destroy` through `set_device_lost_callback`, setting `is_lost`.

use super::{Gpu, Renderer};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};

/// The distinct messages `Gpu::made` has printed, bounded: an error inside the frame would
/// otherwise print on every frame.
#[cfg(not(target_arch = "wasm32"))]
const PRINTED: usize = 16;

/// Shared callback state owned by a [`Gpu`] and cloned into a [`Renderer`]'s [`GpuHost`].
///
/// Sharing `lost`, `uncaptured_logged`, and the deduplication log lets
/// [`crate::compose::Frame::restore_device_callbacks`] re-register Rune's single-slot wgpu
/// callbacks against the same state after an embedded engine replaces them, without storing a
/// `wgpu::Device` or `Arc<Gpu>` inside `Renderer`.
#[cfg(not(target_arch = "wasm32"))]
type TerminalLatches = Arc<Mutex<Vec<Arc<super::loss_latch::GpuLossLatch>>>>;

/// One-shot wake hooks registered by `GpuLossPolicy::Recover` hosts on a [`Gpu`]'s shared
/// [`GpuCallbacks`]. Drained once when the device is reported lost unintentionally, so idle
/// `Recover` windows wake promptly to recreate their device and surface.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct RecoverWakes {
    next_id: u64,
    fired: bool,
    hooks: Vec<(u64, crate::runtime::Waker)>,
}

#[cfg(not(target_arch = "wasm32"))]
type RecoverHooks = Arc<Mutex<RecoverWakes>>;

/// Drop guard that unregisters one `GpuLossPolicy::Recover` wake hook from [`GpuCallbacks`].
#[cfg(not(target_arch = "wasm32"))]
#[must_use = "dropping a RecoverWake unregisters its wake hook"]
pub(crate) struct RecoverWake {
    hooks: std::sync::Weak<Mutex<RecoverWakes>>,
    id: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for RecoverWake {
    fn drop(&mut self) {
        if self.id == 0 {
            return;
        }
        let Some(hooks) = self.hooks.upgrade() else { return };
        let removed = {
            let mut wakes = hooks.lock().unwrap_or_else(|e| e.into_inner());
            wakes
                .hooks
                .iter()
                .position(|(id, _)| *id == self.id)
                .map(|idx| wakes.hooks.remove(idx))
        };
        drop(removed);
    }
}

/// Registers `wake` on `recover` until the returned [`RecoverWake`] drops, or invokes `wake`
/// immediately once outside the lock if an unintentional loss has already fired.
#[cfg(not(target_arch = "wasm32"))]
fn register_recover_wake(recover: &RecoverHooks, wake: crate::runtime::Waker) -> RecoverWake {
    let registered = {
        let mut wakes = recover.lock().unwrap_or_else(|e| e.into_inner());
        if wakes.fired {
            None
        } else {
            let id = wakes.next_id.wrapping_add(1).max(1);
            wakes.next_id = id;
            wakes.hooks.push((id, Arc::clone(&wake)));
            Some(id)
        }
    };
    match registered {
        Some(id) => RecoverWake {
            hooks: Arc::downgrade(recover),
            id,
        },
        None => {
            wake();
            RecoverWake {
                hooks: std::sync::Weak::new(),
                id: 0,
            }
        }
    }
}

/// Marks `recover` as fired and invokes every registered wake hook once outside the lock.
/// Repeated loss notifications (such as `mark_lost`/`notify_removed` followed by wgpu's
/// device-lost callback) are no-ops.
#[cfg(not(target_arch = "wasm32"))]
fn fire_recover_wakes(recover: &RecoverHooks) {
    let wakes = {
        let mut wakes = recover.lock().unwrap_or_else(|e| e.into_inner());
        if wakes.fired {
            return;
        }
        wakes.fired = true;
        std::mem::take(&mut wakes.hooks)
    };
    for (_, wake) in wakes {
        wake();
    }
}

#[derive(Clone)]
pub(crate) struct GpuCallbacks {
    lost: Arc<AtomicBool>,
    error_gen: Arc<AtomicU64>,
    uncaptured_logged: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pipelines: super::pipelines::cache::WeakCache,
    #[cfg(target_arch = "wasm32")]
    pipeline_id: Option<super::pipelines::cache::DeviceId>,
    #[cfg(not(target_arch = "wasm32"))]
    printed: Arc<Mutex<Printed>>,
    #[cfg(not(target_arch = "wasm32"))]
    terminal: TerminalLatches,
    #[cfg(not(target_arch = "wasm32"))]
    clean_drop: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    recover: RecoverHooks,
    #[cfg(target_arch = "wasm32")]
    web: Arc<Mutex<Option<crate::platform::web::health::WebRestore>>>,
}

/// Host GPU handles and callback state attached to a [`Renderer`] for [`crate::compose::Frame`].
///
/// Intentionally holds only `wgpu::Instance`, `wgpu::Adapter`, [`GpuCallbacks`] and a `Weak` lease
/// — never a `wgpu::Device` or `Arc<Gpu>` — so dropping `Gpu` and `Renderer` on Windows D3D12 never pins
/// a removed `ID3D12Device`.
pub(crate) struct GpuHost {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    callbacks: GpuCallbacks,
    /// The `Gpu`'s device and queue, weakly: `Frame::gpu_handle` lends them to workers.
    lease: std::sync::Weak<crate::compose::Lease>,
}

impl GpuHost {
    pub(crate) fn is_lost(&self) -> bool { self.callbacks.is_lost() }
    pub(crate) fn error_gen(&self) -> u64 { self.callbacks.error_gen.load(Ordering::Acquire) }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_lost_or_terminal_failed(&self) -> bool { self.callbacks.is_lost() || self.callbacks.any_terminal_failed() }
}

impl GpuCallbacks {
    pub(crate) fn new(
        device: &wgpu::Device,
        draws_surfaces: bool,
        pipelines: &super::pipelines::cache::DevicePipelineGuard,
    ) -> Self {
        let lost = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_arch = "wasm32"))]
        let pipelines = pipelines.downgrade();
        #[cfg(target_arch = "wasm32")]
        let pipeline_id = pipelines.id();
        #[cfg(not(target_arch = "wasm32"))]
        let terminal: TerminalLatches = Arc::default();
        #[cfg(not(target_arch = "wasm32"))]
        let clean_drop = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_arch = "wasm32"))]
        let recover = RecoverHooks::default();
        #[cfg(not(target_arch = "wasm32"))]
        install_lost_callback(
            device,
            &lost,
            pipelines.clone(),
            Arc::clone(&terminal),
            Arc::clone(&clean_drop),
            Arc::clone(&recover),
        );
        #[cfg(target_arch = "wasm32")]
        install_lost_callback_web(device, &lost, pipeline_id);
        let callbacks = Self {
            lost,
            error_gen: Arc::default(),
            uncaptured_logged: Arc::new(AtomicBool::new(false)),
            #[cfg(not(target_arch = "wasm32"))]
            pipelines,
            #[cfg(target_arch = "wasm32")]
            pipeline_id,
            #[cfg(not(target_arch = "wasm32"))]
            printed: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            terminal,
            #[cfg(not(target_arch = "wasm32"))]
            clean_drop,
            #[cfg(not(target_arch = "wasm32"))]
            recover,
            #[cfg(target_arch = "wasm32")]
            web: Arc::default(),
        };
        if draws_surfaces {
            callbacks.install_surface_error_policy(device);
        }
        callbacks
    }

    /// Attaches a `GpuLossPolicy::Terminal` latch to this shared callback state and installs both
    /// device-lost and uncaptured-error callbacks (even under `cfg(test)`) onto the same latch.
    /// Uses multiset registration so multiple owners sharing one `Arc<GpuLossLatch>` (for example
    /// an app's main window and owned overlay on a pooled `Gpu`) each detach their own hold
    /// independently.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn attach_terminal_latch(
        &self,
        device: &wgpu::Device,
        latch: Arc<super::loss_latch::GpuLossLatch>,
    ) {
        {
            let mut list = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
            list.push(latch);
        }
        self.uncaptured_logged.store(true, Ordering::Release);
        install_lost_callback(
            device,
            &self.lost,
            self.pipelines.clone(),
            Arc::clone(&self.terminal),
            Arc::clone(&self.clean_drop),
            Arc::clone(&self.recover),
        );
        install_uncaptured_terminal(device, Arc::clone(&self.printed), Arc::clone(&self.terminal), Arc::clone(&self.error_gen));
    }

    /// Removes one registration of `latch` from this GPU's terminal-latch list so a clean release
    /// or park of one window/overlay never suppresses `DeviceLostReason::Destroyed` on sibling
    /// `Terminal` owners still sharing the same `Gpu`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn detach_terminal_latch(&self, latch: &Arc<super::loss_latch::GpuLossLatch>) {
        let mut list = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = list.iter().position(|existing| Arc::ptr_eq(existing, latch)) {
            list.swap_remove(pos);
        }
    }

    /// True if any `Terminal` latch still attached to this device has tripped.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn any_terminal_failed(&self) -> bool {
        self.terminal.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|l| l.is_failed())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn mark_lost(&self) {
        self.lost.store(true, Ordering::Release);
        if let Some(cache) = self.pipelines.upgrade() {
            cache.evict();
        }
        fire_recover_wakes(&self.recover);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn mark_clean_drop(&self) {
        self.clean_drop.store(true, Ordering::Release);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn add_recover_wake(&self, wake: crate::runtime::Waker) -> RecoverWake {
        register_recover_wake(&self.recover, wake)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn recover_wake_count(&self) -> usize {
        self.recover.lock().unwrap_or_else(|e| e.into_inner()).hooks.len()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn notify_removed(&self) {
        self.lost.store(true, Ordering::Release);
        if let Some(cache) = self.pipelines.upgrade() {
            cache.evict();
        }
        let latches = self.terminal.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for latch in latches {
            let _ = latch.record_failure(
                super::loss_latch::GpuFailureKind::DeviceRemoved,
                "the GPU device was removed (D3D12)",
            );
        }
        fire_recover_wakes(&self.recover);
    }

    pub(crate) fn install_surface_error_policy(&self, device: &wgpu::Device) {
        if self.uncaptured_logged.swap(true, Ordering::AcqRel) {
            return;
        }
        // On wasm32, `platform::web::health::watch` owns uncaptured error logging for both WebGPU
        // (through JS, avoiding wgpu's panic on `GPUInternalError`) and WebGL2 (to `console.error`,
        // where `eprintln!` is silent).
        #[cfg(not(target_arch = "wasm32"))]
        if should_log_uncaptured() {
            log_uncaptured(device, Arc::clone(&self.printed), Arc::clone(&self.error_gen));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = device;
    }

    #[cfg(test)]
    pub(crate) fn has_surface_error_policy(&self) -> bool {
        self.uncaptured_logged.load(Ordering::Acquire)
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub(crate) fn lost_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.lost)
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn set_web_restore(&self, restore: crate::platform::web::health::WebRestore) {
        *self.web.lock().unwrap_or_else(|e| e.into_inner()) = Some(restore);
    }

    /// Re-installs Rune's device-lost and (where enabled) uncaptured-error callbacks on `device`.
    pub(crate) fn restore(&self, device: &wgpu::Device) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            install_lost_callback(
                device,
                &self.lost,
                self.pipelines.clone(),
                Arc::clone(&self.terminal),
                Arc::clone(&self.clean_drop),
                Arc::clone(&self.recover),
            );
            let has_terminal = !self.terminal.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
            if has_terminal {
                install_uncaptured_terminal(device, Arc::clone(&self.printed), Arc::clone(&self.terminal), Arc::clone(&self.error_gen));
            } else if self.uncaptured_logged.load(Ordering::Acquire) && should_log_uncaptured() {
                log_uncaptured(device, Arc::clone(&self.printed), Arc::clone(&self.error_gen));
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let web = self.web.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(web) = web {
                web.restore(device);
            } else if device.as_webgpu().is_some() {
                crate::platform::web::health::restore_webgpu(device);
            } else {
                install_lost_callback_web(device, &self.lost, self.pipeline_id);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn install_lost_callback(
    device: &wgpu::Device,
    lost: &Arc<AtomicBool>,
    pipelines: super::pipelines::cache::WeakCache,
    terminal: TerminalLatches,
    clean_drop: Arc<AtomicBool>,
    recover: RecoverHooks,
) {
    let lost_by_callback = Arc::clone(lost);
    device.set_device_lost_callback(move |reason, message| {
        // Before anything reads it: a lost device's surface can't be configured, and wgpu
        // reports that failure nowhere (`is_lost`).
        lost_by_callback.store(true, Ordering::Release);
        if let Some(cache) = pipelines.upgrade() {
            cache.evict();
        }
        let destroyed = matches!(reason, wgpu::DeviceLostReason::Destroyed);
        let intentional_drop = destroyed && clean_drop.load(Ordering::Acquire);
        if !intentional_drop {
            let latches = terminal.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if !latches.is_empty() {
                let text = format_device_lost_message(reason, &message);
                for latch in latches {
                    let _ = latch.record_device_lost(destroyed, text.clone());
                }
            }
            fire_recover_wakes(&recover);
        }
        // No panic here, in tests either: wgpu calls this inside its own work (a submission,
        // a queue's drop) and a panic there could abort the process. A test fails at its
        // next wait instead (`rune_gpu::health::poll` returns `Lost`).
        eprintln!("rune: the GPU device was lost ({reason:?}): {message}");
        report_device_lost(intentional_drop, reason, &message);
    });
}

#[cfg(target_arch = "wasm32")]
fn install_lost_callback_web(
    device: &wgpu::Device,
    lost: &Arc<AtomicBool>,
    pipeline_id: Option<super::pipelines::cache::DeviceId>,
) {
    let lost_by_callback = Arc::clone(lost);
    device.set_device_lost_callback(move |_reason, _message| {
        lost_by_callback.store(true, Ordering::Release);
        super::pipelines::cache::evict_by_id(pipeline_id);
    });
}

/// Minimum uniform buffer binding size Rune's blur passes bind (`layer_blur::Uniforms` is 2080 bytes).
const MIN_UNIFORM_BINDING_BYTES: u64 = 2080;
/// Minimum buffer size needed for globals, blur uniforms, and the initial instance buffer.
const MIN_BUFFER_BYTES: u64 = 4096;
/// Number of inter-stage shader variables `shader.wgsl` `struct Out` passes (`@location(0..=8)`).
const MIN_INTER_STAGE_VARIABLES: u32 = 9;

/// Checks that `limits` satisfies the minimum hardware limits Rune's renderer depends on.
pub(super) fn validate_wgpu_limits(limits: &wgpu::Limits) -> Result<(), String> {
    let min_tex = crate::text::ATLAS_SIZE;
    let min_attrs = super::metallib::UBER_VERTEX_ATTRS.len() as u32;
    let min_stride = std::mem::size_of::<super::Instance>() as u32;
    let checks_u32: [(&str, u32, u32); 12] = [
        ("max_texture_dimension_2d", limits.max_texture_dimension_2d, min_tex),
        ("max_bind_groups", limits.max_bind_groups, 1),
        ("max_bindings_per_bind_group", limits.max_bindings_per_bind_group, 5),
        ("max_uniform_buffers_per_shader_stage", limits.max_uniform_buffers_per_shader_stage, 2),
        ("max_sampled_textures_per_shader_stage", limits.max_sampled_textures_per_shader_stage, 3),
        ("max_samplers_per_shader_stage", limits.max_samplers_per_shader_stage, 1),
        ("max_dynamic_uniform_buffers_per_pipeline_layout", limits.max_dynamic_uniform_buffers_per_pipeline_layout, 1),
        ("max_vertex_buffers", limits.max_vertex_buffers, 1),
        ("max_vertex_attributes", limits.max_vertex_attributes, min_attrs),
        ("max_vertex_buffer_array_stride", limits.max_vertex_buffer_array_stride, min_stride),
        ("max_inter_stage_shader_variables", limits.max_inter_stage_shader_variables, MIN_INTER_STAGE_VARIABLES),
        ("max_color_attachments", limits.max_color_attachments, 1),
    ];
    for (name, actual, min) in checks_u32 {
        if actual < min {
            return Err(format!("wgpu device limit {name} is {actual}, but Rune requires at least {min}"));
        }
    }
    let checks_u64: [(&str, u64, u64); 2] = [
        ("max_uniform_buffer_binding_size", limits.max_uniform_buffer_binding_size, MIN_UNIFORM_BINDING_BYTES),
        ("max_buffer_size", limits.max_buffer_size, MIN_BUFFER_BYTES),
    ];
    for (name, actual, min) in checks_u64 {
        if actual < min {
            return Err(format!("wgpu device limit {name} is {actual}, but Rune requires at least {min}"));
        }
    }
    if limits.min_uniform_buffer_offset_alignment == 0 || limits.min_uniform_buffer_offset_alignment > 256 {
        return Err(format!(
            "wgpu device limit min_uniform_buffer_offset_alignment is {}, but Rune requires 1..=256",
            limits.min_uniform_buffer_offset_alignment,
        ));
    }
    Ok(())
}

/// Validates that an externally supplied `adapter` and `device` match and meet Rune's minimum
/// renderer limits and feature requirements.
pub(super) fn validate_wgpu_device(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Result<(), String> {
    let adapter_info = adapter.get_info();
    let device_info = device.adapter_info();
    if adapter_info != device_info {
        return Err(format!(
            "wgpu device adapter ({}, {:?}) does not match the provided adapter ({}, {:?})",
            device_info.name, device_info.backend, adapter_info.name, adapter_info.backend,
        ));
    }
    if !adapter.features().contains(device.features()) {
        return Err("wgpu device enables features not supported by the provided adapter".into());
    }
    validate_wgpu_limits(&device.limits())
}

impl Gpu {
    /// A GPU over a device made elsewhere (`device_on`, a native backend, an example): Rune
    /// watches it for loss, and on a surface device logs its uncaptured errors rather than
    /// letting wgpu's default handler panic the app. That handler replaces any handler set on
    /// the device before it was handed over.
    pub fn from_device(instance: wgpu::Instance, adapter: wgpu::Adapter, device: wgpu::Device, queue: wgpu::Queue) -> Gpu {
        Self::made(instance, adapter, device, queue, true)
    }

    /// `from_device`, saying whether this device draws surfaces (`Host::try_create`,
    /// `Overlay::attach`): only those log uncaptured errors. A headless device is usually a
    /// test's or an offscreen render's, where a validation error should still fail loudly, and
    /// under `cfg(test)` nothing logs so Rune's own tests see wgpu's panic.
    pub(crate) fn made(instance: wgpu::Instance, adapter: wgpu::Adapter, device: wgpu::Device, queue: wgpu::Queue,
        draws_surfaces: bool) -> Gpu {
        let info = adapter.get_info();
        let backend = info.backend;
        #[cfg(not(target_arch = "wasm32"))]
        let whole_frames_reason = rune_gpu::present_policy::whole_frames_reason(&info);
        super::gpu_events::record_ready(draws_surfaces, backend);
        let pipelines = super::pipelines::cache::DevicePipelineGuard::register(&adapter, &device);
        let callbacks = GpuCallbacks::new(&device, draws_surfaces, &pipelines);
        let removal = rune_gpu::health::Removal::watch(&device);
        let lease = crate::compose::Lease::new(&device, &queue);
        Gpu {
            instance,
            adapter,
            pipelines,
            device,
            queue,
            #[cfg(not(target_arch = "wasm32"))]
            backend,
            #[cfg(not(target_arch = "wasm32"))]
            whole_frames_reason,
            callbacks,
            removal,
            lease,
            device_key: crate::compose::DeviceKey::next(),
        }
    }

    /// Cached wgpu backend for this device (avoids per-frame `adapter.get_info()` allocations).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn backend(&self) -> wgpu::Backend {
        self.backend
    }

    /// Installs Rune's uncaptured-error logger on a device that draws surfaces, at most once.
    ///
    /// Headless devices (`Gpu::headless`, `Gpu::try_new(_, None)`, `Gpu::for_headless_setup`)
    /// never call this so offscreen renders and tests keep wgpu's validation panic. Surface
    /// devices call it at creation (`Gpu::made(..., true)`) and on surface adoption
    /// (`Gpu::for_surface_setup`); repeat calls are no-ops so the handler is never installed twice.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn install_surface_error_policy(&self) {
        self.callbacks.install_surface_error_policy(&self.device);
    }

    #[cfg(test)]
    pub(crate) fn has_surface_error_policy(&self) -> bool {
        self.callbacks.has_surface_error_policy()
    }

    /// Whether the device went away: a driver reset, a GPU removed, a resume from Modern Standby.
    /// Nothing can be drawn with it, and its surfaces can't be configured, so its owner makes a
    /// new GPU and surface instead (`Host::reattach`).
    /// On D3D12 the device is asked too: wgpu hears of a removal only at the next submission.
    pub fn is_lost(&self) -> bool {
        if self.callbacks.is_lost() {
            return true;
        }
        if self.removal.removed() {
            self.pipelines.evict();
            return true;
        }
        false
    }

    /// Registers a one-shot wake hook for an active `GpuLossPolicy::Recover` host until the
    /// returned [`RecoverWake`] drops. Invokes `wake` immediately if an unintentional loss already
    /// fired on this device.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn add_recover_wake(&self, wake: crate::runtime::Waker) -> RecoverWake {
        self.callbacks.add_recover_wake(wake)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn recover_wake_count(&self) -> usize {
        self.callbacks.recover_wake_count()
    }

    /// Attaches a `GpuLossPolicy::Terminal` latch onto this GPU's shared `GpuCallbacks`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn attach_terminal_latch(&self, latch: Arc<super::loss_latch::GpuLossLatch>) {
        self.callbacks.attach_terminal_latch(&self.device, latch);
    }

    /// Samples Windows D3D12 device removal and latches attached terminal latches immediately.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn sample_removal(&self) -> bool {
        if self.removal.removed() {
            self.callbacks.notify_removed();
            true
        } else {
            false
        }
    }

    /// Marks this GPU lost so shared overlays and sibling windows stop using it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn mark_lost(&self) { self.callbacks.mark_lost(); }
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn bump_error_gen(&self) { self.callbacks.error_gen.fetch_add(1, Ordering::Release); }

    /// Removes one registration of `latch` from this GPU's shared callbacks.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn detach_terminal_latch(&self, latch: &Arc<super::loss_latch::GpuLossLatch>) {
        self.callbacks.detach_terminal_latch(latch);
    }

    /// Marks an upcoming drop of this healthy GPU as intentional ONLY when the caller holds the
    /// final `Arc` (`is_last_arc == true`), after detaching `latch` from this GPU's callbacks.
    /// When other owners still share this `Gpu`, removes only `latch` without setting the
    /// device-wide `clean_drop` flag so sibling `Terminal` windows still catch `Destroyed`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prepare_clean_drop_for(
        &self,
        latch: &Arc<super::loss_latch::GpuLossLatch>,
        is_last_arc: bool,
    ) {
        self.callbacks.detach_terminal_latch(latch);
        if is_last_arc && !latch.is_failed() {
            self.callbacks.mark_clean_drop();
            latch.detach();
        }
    }

    /// Process-unique key identifying this GPU's device (`Frame::device_key`).
    #[inline]
    pub(crate) fn device_key(&self) -> crate::compose::DeviceKey { self.device_key }

    /// A handle to this GPU's device for worker threads, for the frames whose key is `key` (the
    /// renderer drawing them).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn handle(&self, key: crate::compose::DeviceKey) -> crate::compose::GpuHandle {
        crate::compose::GpuHandle::new(Arc::downgrade(&self.lease), self.callbacks.lost_flag(), key)
    }

    /// Captures the owning instance, adapter, and shared callback state for a [`Renderer`].
    pub(crate) fn host(&self) -> GpuHost {
        GpuHost {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            callbacks: self.callbacks.clone(),
            lease: Arc::downgrade(&self.lease),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn lost_flag(&self) -> Arc<AtomicBool> {
        self.callbacks.lost_flag()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn set_web_restore(&self, restore: crate::platform::web::health::WebRestore) {
        self.callbacks.set_web_restore(restore);
    }
}

impl Renderer {
    /// Attaches the owning [`Gpu`]'s instance, adapter, and callback state once at renderer setup
    /// so custom compositors can borrow them through [`crate::compose::Frame`].
    pub(crate) fn attach_gpu(&mut self, gpu: &Gpu) {
        self.device_key = gpu.device_key();
        self.gpu_host = Some(gpu.host());
    }

    pub(crate) fn gpu_instance(&self) -> Option<&wgpu::Instance> {
        self.gpu_host.as_ref().map(|host| &host.instance)
    }

    pub(crate) fn gpu_adapter(&self) -> Option<&wgpu::Adapter> {
        self.gpu_host.as_ref().map(|host| &host.adapter)
    }

    pub(crate) fn gpu_handle(&self) -> Option<crate::compose::GpuHandle> {
        let host = self.gpu_host.as_ref()?;
        Some(crate::compose::GpuHandle::new(host.lease.clone(), host.callbacks.lost_flag(), self.device_key()))
    }

    pub(crate) fn restore_device_callbacks(&self, device: &wgpu::Device) {
        if let Some(host) = &self.gpu_host {
            host.callbacks.restore(device);
        }
    }
}

/// What `log_uncaptured` has printed: each distinct message once, up to `PRINTED`, then one
/// line saying the rest are silent.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Printed {
    seen: Vec<String>,
    silenced: bool,
}

#[cfg(not(target_arch = "wasm32"))]
fn format_device_lost_message(reason: wgpu::DeviceLostReason, message: &str) -> String {
    if message.trim().is_empty() {
        format!("the GPU device was lost ({reason:?})")
    } else {
        format!("the GPU device was lost ({reason:?}): {message}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn report_device_lost(intentional_drop: bool, reason: wgpu::DeviceLostReason, message: &str) {
    if intentional_drop {
        return;
    }
    let text = format_device_lost_message(reason, message);
    // `rune_core::diagnostic::emit` runs hooks inside `catch_unwind` so a panicking hook never
    // unwinds through wgpu's `set_device_lost_callback`.
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuDeviceLost,
        None,
        &text,
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn print_once(printed: &Mutex<Printed>, message: String) {
    let entry = {
        let mut printed = printed.lock().unwrap_or_else(|e| e.into_inner());
        if printed.silenced || printed.seen.contains(&message) {
            None
        } else if printed.seen.len() < PRINTED {
            let diag = format!("a GPU error went uncaptured: {message}");
            printed.seen.push(message);
            Some((
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::GpuUncapturedError,
                diag,
            ))
        } else {
            printed.silenced = true;
            Some((
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::DiagnosticsMuted,
                format!("{PRINTED} distinct GPU errors went uncaptured; further uncaptured GPU errors are not shown"),
            ))
        }
    };
    if let Some((severity, code, diag)) = entry {
        eprintln!("rune: {diag}");
        // `rune_core::diagnostic::emit` runs hooks inside `catch_unwind` so a panicking hook
        // never unwinds through wgpu's `on_uncaptured_error` callback.
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Gpu,
            severity,
            code,
            None,
            &diag,
        );
    }
}

/// Prints each uncaptured error once, up to `PRINTED` distinct messages, then one line saying
/// further ones are not shown. A scoped error (a `push_error_scope`, as `window::configure`
/// uses) still goes to its scope first; this is the fallback for errors nothing else caught.
#[cfg(not(target_arch = "wasm32"))]
fn install_uncaptured_terminal(
    device: &wgpu::Device,
    printed: Arc<Mutex<Printed>>,
    terminal: TerminalLatches,
    error_gen: Arc<AtomicU64>,
) {
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        error_gen.fetch_add(1, Ordering::Release);
        let message = error.to_string();
        // Only real DeviceLost/DeviceRemoved sets `callbacks.lost = true`. On an uncaptured
        // error, trip and detach only the attached `Terminal` latches so a sibling `Recover`
        // window sharing a healthy `Gpu` keeps drawing uninterrupted.
        let latches = {
            let mut list = terminal.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *list)
        };
        for latch in latches {
            let _ = latch.record_failure(
                super::loss_latch::GpuFailureKind::UncapturedError,
                format!("uncaptured GPU error: {message}"),
            );
        }
        print_once(&printed, message);
    }));
}

#[cfg(not(target_arch = "wasm32"))]
fn log_uncaptured(device: &wgpu::Device, printed: Arc<Mutex<Printed>>, error_gen: Arc<AtomicU64>) {
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        error_gen.fetch_add(1, Ordering::Release);
        print_once(&printed, error.to_string());
    }));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
static INSTALL_UNCAPTURED_IN_TEST: AtomicBool = AtomicBool::new(false);

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn enable_uncaptured_logging_for_test() {
    INSTALL_UNCAPTURED_IN_TEST.store(true, Ordering::Release);
}

#[cfg(not(target_arch = "wasm32"))]
fn should_log_uncaptured() -> bool {
    #[cfg(not(test))]
    { true }
    #[cfg(test)]
    { INSTALL_UNCAPTURED_IN_TEST.load(Ordering::Acquire) }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "gpu_loss_tests.rs"]
mod tests;

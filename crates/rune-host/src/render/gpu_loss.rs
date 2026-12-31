//! Device loss: the callback that tells Rune a device went away, and what a surface does about
//! it (`window/host/create.rs::Host::reattach`). wgpu reports a dead device only through
//! `Device::set_device_lost_callback`; `Surface::configure`'s `DeviceLost` is dropped, so a lost
//! device would otherwise surface as a panic on the surface's next drawable.
//!
//! The native Metal backend (`gpu/metal/device.rs`) reports both failed command buffers and
//! `Device::destroy` through `set_device_lost_callback`, setting `is_lost`.

use super::Gpu;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod report;
#[doc(hidden)] pub mod gpu;
mod limits;

#[doc(hidden)] pub use limits::validate_wgpu_device;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use limits::validate_wgpu_limits;
#[cfg(not(target_arch = "wasm32"))]
use report::{
    Printed, format_device_lost_message, install_uncaptured_terminal, log_uncaptured,
    report_device_lost, restore_headless_uncaptured, should_log_uncaptured,
};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use report::DIAGNOSTIC_TEST_LOCK;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use report::{PRINTED, enable_uncaptured_logging_for_test, print_once};

/// Shared callback state owned by a [`Gpu`] and cloned into a [`super::Renderer`]'s [`GpuHost`].
///
/// Sharing `lost`, `uncaptured_logged`, and the deduplication log lets
/// [`crate::compose::Frame::restore_device_callbacks`] re-register Rune's single-slot wgpu
/// callbacks against the same state after an embedded engine replaces them, without storing a
/// `wgpu::Device` or `Arc<Gpu>` inside `Renderer`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub type TerminalLatches = Arc<Mutex<Vec<Arc<super::loss_latch::GpuLossLatch>>>>;

/// Owns the shared terminal-latch list and decrements each latch's registration count when the
/// last [`GpuCallbacks`] clone drops with registrations still attached.
#[cfg(not(target_arch = "wasm32"))]
struct TerminalLatchGuard {
    terminal: TerminalLatches,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TerminalLatchGuard {
    fn drop(&mut self) {
        let latches = {
            let mut list = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *list)
        };
        for latch in latches {
            latch.note_gpu_detached();
        }
    }
}

/// One-shot wake hooks registered by `GpuLossPolicy::Recover` hosts on a [`Gpu`]'s shared
/// [`GpuCallbacks`]. Drained once when the device is reported lost unintentionally, so idle
/// `Recover` windows wake promptly to recreate their device and surface.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[doc(hidden)] pub struct RecoverWakes {
    next_id: u64,
    #[doc(hidden)] pub fired: bool,
    #[doc(hidden)] pub hooks: Vec<(u64, crate::runtime::Waker)>,
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub type RecoverHooks = Arc<Mutex<RecoverWakes>>;

/// Drop guard that unregisters one `GpuLossPolicy::Recover` wake hook from [`GpuCallbacks`].
#[cfg(not(target_arch = "wasm32"))]
#[must_use = "dropping a RecoverWake unregisters its wake hook"]
#[doc(hidden)] pub struct RecoverWake {
    #[doc(hidden)] pub hooks: std::sync::Weak<Mutex<RecoverWakes>>,
    #[doc(hidden)] pub id: u64,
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
                .map(|idx| wakes.hooks.swap_remove(idx))
        };
        drop(removed);
    }
}

/// Registers `wake` on `recover` until the returned [`RecoverWake`] drops, or invokes `wake`
/// immediately once outside the lock if an unintentional loss has already fired.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn register_recover_wake(recover: &RecoverHooks, wake: crate::runtime::Waker) -> RecoverWake {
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
#[doc(hidden)] pub fn fire_recover_wakes(recover: &RecoverHooks) {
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
#[doc(hidden)] pub struct GpuCallbacks {
    #[doc(hidden)] pub lost: Arc<AtomicBool>,
    error_gen: Arc<AtomicU64>,
    uncaptured_logged: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pipelines: super::pipelines::cache::WeakCache,
    #[cfg(not(target_arch = "wasm32"))]
    image_uploader_key: u64,
    #[cfg(target_arch = "wasm32")]
    pipeline_id: Option<super::pipelines::cache::DeviceId>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub printed: Arc<Mutex<Printed>>,
    #[cfg(not(target_arch = "wasm32"))]
    terminal: TerminalLatches,
    #[cfg(not(target_arch = "wasm32"))]
    _terminal_guard: Arc<TerminalLatchGuard>,
    #[cfg(not(target_arch = "wasm32"))]
    clean_drop: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    recover: RecoverHooks,
    #[cfg(target_arch = "wasm32")]
    web: Arc<Mutex<Option<crate::platform::target_hooks::WebRestoreHook>>>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web_canvas_profile: Arc<Mutex<crate::platform::target_hooks::WebGpuCanvasProfile>>,
}

/// Host GPU handles and callback state attached to a [`super::Renderer`] for [`crate::compose::Frame`].
///
/// Intentionally holds only `wgpu::Instance`, `wgpu::Adapter`, [`GpuCallbacks`] and a `Weak` lease
/// — never a `wgpu::Device` or `Arc<Gpu>` — so dropping `Gpu` and `Renderer` on Windows D3D12 never pins
/// a removed `ID3D12Device`.
#[doc(hidden)] pub struct GpuHost {
    #[doc(hidden)] pub instance: rune_gpu::Instance,
    #[doc(hidden)] pub adapter: rune_gpu::Adapter,
    #[doc(hidden)] pub outline_gliding: bool,
    #[doc(hidden)] pub callbacks: GpuCallbacks,
    /// The `Gpu`'s device and queue, weakly: `Frame::gpu_handle` lends them to workers.
    #[doc(hidden)] pub lease: std::sync::Weak<crate::compose::Lease>,
}

impl GpuCallbacks {
    #[doc(hidden)] pub fn new(
        device: &rune_gpu::Device,
        draws_surfaces: bool,
        pipelines: &super::pipelines::cache::DevicePipelineGuard,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        device_key: crate::compose::DeviceKey,
    ) -> Self {
        let lost = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_arch = "wasm32"))]
        let pipelines = pipelines.downgrade();
        #[cfg(not(target_arch = "wasm32"))]
        let image_uploader_key = device_key.as_u64();
        #[cfg(target_arch = "wasm32")]
        let pipeline_id = pipelines.id();
        #[cfg(not(target_arch = "wasm32"))]
        let terminal: TerminalLatches = Arc::default();
        #[cfg(not(target_arch = "wasm32"))]
        let terminal_guard = Arc::new(TerminalLatchGuard { terminal: Arc::clone(&terminal) });
        #[cfg(not(target_arch = "wasm32"))]
        let clean_drop = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_arch = "wasm32"))]
        let recover = RecoverHooks::default();
        #[cfg(not(target_arch = "wasm32"))]
        install_lost_callback(
            device,
            &lost,
            pipelines.clone(),
            image_uploader_key,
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
            #[cfg(not(target_arch = "wasm32"))]
            image_uploader_key,
            #[cfg(target_arch = "wasm32")]
            pipeline_id,
            #[cfg(not(target_arch = "wasm32"))]
            printed: Arc::default(),
            #[cfg(not(target_arch = "wasm32"))]
            terminal,
            #[cfg(not(target_arch = "wasm32"))]
            _terminal_guard: terminal_guard,
            #[cfg(not(target_arch = "wasm32"))]
            clean_drop,
            #[cfg(not(target_arch = "wasm32"))]
            recover,
            #[cfg(target_arch = "wasm32")]
            web: Arc::default(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            web_canvas_profile: Arc::default(),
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
    #[doc(hidden)] pub fn attach_terminal_latch(
        &self,
        device: &rune_gpu::Device,
        latch: Arc<super::loss_latch::GpuLossLatch>,
    ) {
        {
            let mut list = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
            list.push(Arc::clone(&latch));
            latch.note_gpu_attached();
        }
        self.uncaptured_logged.store(true, Ordering::Release);
        install_lost_callback(
            device,
            &self.lost,
            self.pipelines.clone(),
            self.image_uploader_key,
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
    #[doc(hidden)] pub fn detach_terminal_latch(&self, latch: &Arc<super::loss_latch::GpuLossLatch>) {
        let removed = {
            let mut list = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
            list.iter()
                .position(|existing| Arc::ptr_eq(existing, latch))
                .map(|pos| list.swap_remove(pos))
        };
        if let Some(removed) = removed {
            removed.note_gpu_detached();
            drop(removed);
        }
    }

    /// True if any `Terminal` latch still attached to this device has tripped.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn any_terminal_failed(&self) -> bool {
        self.terminal.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|l| l.is_failed())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn mark_lost(&self) {
        self.lost.store(true, Ordering::Release);
        rune_render_core::evict_image_uploader_by_key(self.image_uploader_key);
        if let Some(cache) = self.pipelines.upgrade() {
            cache.evict();
        }
        fire_recover_wakes(&self.recover);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn mark_clean_drop(&self) {
        self.clean_drop.store(true, Ordering::Release);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn add_recover_wake(&self, wake: crate::runtime::Waker) -> RecoverWake {
        register_recover_wake(&self.recover, wake)
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn recover_wake_count(&self) -> usize {
        self.recover.lock().unwrap_or_else(|e| e.into_inner()).hooks.len()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn notify_removed(&self) {
        self.lost.store(true, Ordering::Release);
        rune_render_core::evict_image_uploader_by_key(self.image_uploader_key);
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

    #[doc(hidden)] pub fn install_surface_error_policy(&self, device: &rune_gpu::Device) {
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

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn install_headless_error_policy(
        &self,
        device: &rune_gpu::Device,
        backend: rune_gpu::Backend,
    ) {
        let has_terminal = !self.terminal.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        if has_terminal || !self.uncaptured_logged.swap(false, Ordering::AcqRel) {
            return;
        }
        if should_log_uncaptured() {
            restore_headless_uncaptured(device, backend);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_surface_error_policy(&self) -> bool {
        self.uncaptured_logged.load(Ordering::Acquire)
    }

    #[doc(hidden)] pub fn is_lost(&self) -> bool { self.lost.load(Ordering::Acquire) }
    #[doc(hidden)] pub fn error_gen(&self) -> u64 { self.error_gen.load(Ordering::Acquire) }

    #[doc(hidden)] pub fn lost_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.lost)
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn error_gen_flag(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.error_gen)
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn set_web_restore(&self, restore: crate::platform::target_hooks::WebRestoreHook) {
        *self.web.lock().unwrap_or_else(|e| e.into_inner()) = Some(restore);
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn web_canvas_profile(&self) -> crate::platform::target_hooks::WebGpuCanvasProfile {
        *self.web_canvas_profile.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn set_web_canvas_profile(&self, profile: crate::platform::target_hooks::WebGpuCanvasProfile) {
        *self.web_canvas_profile.lock().unwrap_or_else(|e| e.into_inner()) = profile;
    }

    /// Re-installs Rune's device-lost and (where enabled) uncaptured-error callbacks on `device`.
    #[doc(hidden)] pub fn restore(&self, device: &rune_gpu::Device) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            install_lost_callback(
                device,
                &self.lost,
                self.pipelines.clone(),
                self.image_uploader_key,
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
                web(device);
            } else if device.as_webgpu().is_some() {
                crate::platform::target_hooks::web_restore_webgpu(device);
            } else {
                install_lost_callback_web(device, &self.lost, self.pipeline_id);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn install_lost_callback(
    device: &rune_gpu::Device,
    lost: &Arc<AtomicBool>,
    pipelines: super::pipelines::cache::WeakCache,
    image_uploader_key: u64,
    terminal: TerminalLatches,
    clean_drop: Arc<AtomicBool>,
    recover: RecoverHooks,
) {
    let lost_by_callback = Arc::clone(lost);
    device.set_device_lost_callback(move |reason, message| {
        // Before anything reads it: a lost device's surface can't be configured, and wgpu
        // reports that failure nowhere (`is_lost`).
        lost_by_callback.store(true, Ordering::Release);
        rune_render_core::evict_image_uploader_by_key(image_uploader_key);
        if let Some(cache) = pipelines.upgrade() {
            cache.evict();
        }
        let destroyed = matches!(reason, rune_gpu::DeviceLostReason::Destroyed);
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
    device: &rune_gpu::Device,
    lost: &Arc<AtomicBool>,
    pipeline_id: Option<super::pipelines::cache::DeviceId>,
) {
    let lost_by_callback = Arc::clone(lost);
    device.set_device_lost_callback(move |_reason, _message| {
        lost_by_callback.store(true, Ordering::Release);
        super::pipelines::cache::evict_by_id(pipeline_id);
    });
}

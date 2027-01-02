//! `Gpu`'s device-loss surface: construction over a device made elsewhere, loss checks and the
//! `Recover` / `Terminal` policy hooks.

use super::*;

impl Gpu {
    /// A GPU over a device made elsewhere (`device_on`, a native backend, an example): Rune
    /// watches it for loss, and on a surface device logs its uncaptured errors rather than
    /// letting wgpu's default handler panic the app. That handler replaces any handler set on
    /// the device before it was handed over.
    pub fn from_device(instance: rune_gpu::Instance, adapter: rune_gpu::Adapter, device: rune_gpu::Device, queue: rune_gpu::Queue) -> Gpu {
        Self::made(instance, adapter, device, queue, true)
    }

    /// `from_device`, saying whether this device draws surfaces (`Host::try_create`,
    /// `Overlay::attach`): only those log uncaptured errors. A headless device is usually a
    /// test's or an offscreen render's, where a validation error should still fail loudly, and
    /// under `cfg(test)` nothing logs so Rune's own tests see wgpu's panic.
    #[doc(hidden)] pub fn made(instance: rune_gpu::Instance, adapter: rune_gpu::Adapter, device: rune_gpu::Device, queue: rune_gpu::Queue,
        draws_surfaces: bool) -> Gpu {
        let info = adapter.get_info();
        let backend = info.backend;
        #[cfg(not(target_arch = "wasm32"))]
        let vendor = info.vendor;
        #[cfg(not(target_arch = "wasm32"))]
        let whole_frames_reason = {
            #[cfg(target_os = "windows")]
            let windows_build = crate::platform::win32::dark_mode::windows_build();
            #[cfg(not(target_os = "windows"))]
            let windows_build = None;
            rune_gpu::present_policy::whole_frames_reason_for_build(&info, windows_build)
        };
        let outline_gliding = rune_gpu::present_policy::outline_gliding_for_adapter(&info);
        crate::render::gpu_events::record_ready(draws_surfaces, backend);
        crate::render::ensure_host_services();
        let device_key = crate::compose::DeviceKey::next();
        let pipelines = crate::render::pipelines::cache::DevicePipelineGuard::register(&adapter, &device);
        let callbacks = GpuCallbacks::new(&device, draws_surfaces, &pipelines, device_key);
        #[cfg(not(target_arch = "wasm32"))]
        let image_uploader = rune_render_core::ImageUploadGuard::register(
            &device,
            &queue,
            device_key,
            callbacks.lost_flag(),
        );
        #[cfg(target_arch = "wasm32")]
        let image_uploader = rune_render_core::ImageUploadGuard::noop();
        let removal = rune_gpu::health::Removal::watch(&device);
        let lease = crate::compose::Lease::new(&device, &queue);
        Gpu {
            instance,
            adapter,
            pipelines,
            image_uploader,
            device,
            queue,
            #[cfg(not(target_arch = "wasm32"))]
            backend,
            #[cfg(not(target_arch = "wasm32"))]
            vendor,
            #[cfg(not(target_arch = "wasm32"))]
            whole_frames_reason,
            outline_gliding,
            callbacks,
            removal,
            lease,
            device_key,
            policy_epoch: crate::gpu::selector::policy_epoch(),
        }
    }

    /// Cached wgpu backend for this device (avoids per-frame `adapter.get_info()` allocations).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn backend(&self) -> rune_gpu::Backend {
        self.backend
    }

    /// Folds a trailing `PRESENT` transition for a DX12 or Vulkan swapchain image onto `encoder`
    /// so `SurfaceTexture::present` can present without a second queue submission.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
    #[inline]
    #[doc(hidden)]
    pub fn transition_for_present(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        texture: &rune_gpu::Texture,
    ) {
        if matches!(self.backend, rune_gpu::Backend::Dx12 | rune_gpu::Backend::Vulkan) {
            encoder.transition_resources(
                core::iter::empty(),
                core::iter::once(rune_gpu::TextureTransition {
                    texture,
                    selector: None,
                    state: rune_gpu::TextureUses::PRESENT,
                }),
            );
        }
    }

    /// Compatibility alias for [`Self::transition_for_present`] on Windows.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)]
    pub fn transition_for_dx12_present(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        texture: &rune_gpu::Texture,
    ) {
        self.transition_for_present(encoder, texture);
    }

    /// Cached adapter PCI vendor ID for this device (avoids `adapter.get_info()` allocations).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn vendor(&self) -> u32 {
        self.vendor
    }

    /// Installs Rune's uncaptured-error logger on a device that draws surfaces, at most once.
    ///
    /// Headless devices (`Gpu::headless`, `Gpu::try_new(_, None)`, `Gpu::for_headless_setup`)
    /// never call this so offscreen renders and tests keep wgpu's validation panic. Surface
    /// devices call it at creation (`Gpu::made(..., true)`) and on surface adoption
    /// (`Gpu::for_surface_setup`); repeat calls are no-ops so the handler is never installed twice.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn install_surface_error_policy(&self) {
        self.callbacks.install_surface_error_policy(&self.device);
    }

    /// Restores the headless uncaptured-error policy on a device created for surfaces (such as a
    /// prewarmed or parked GPU adopted by `HeadlessGpu::try_new_with_policy`), clearing the
    /// surface-error-policy flag so `Frame::restore_device_callbacks` does not reinstall the
    /// surface logger and replacing the active logger callback when `should_log_uncaptured()` is
    /// enabled. Repeat calls and devices with an attached `Terminal` latch are no-ops.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn install_headless_error_policy(&self) {
        self.callbacks.install_headless_error_policy(&self.device, self.backend);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_surface_error_policy(&self) -> bool {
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
            #[cfg(not(target_arch = "wasm32"))]
            self.image_uploader.evict();
            return true;
        }
        false
    }

    /// Registers a one-shot wake hook for an active `GpuLossPolicy::Recover` host until the
    /// returned [`RecoverWake`] drops. Invokes `wake` immediately if an unintentional loss already
    /// fired on this device.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn add_recover_wake(&self, wake: crate::runtime::Waker) -> RecoverWake {
        self.callbacks.add_recover_wake(wake)
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn recover_wake_count(&self) -> usize {
        self.callbacks.recover_wake_count()
    }

    /// Attaches a `GpuLossPolicy::Terminal` latch onto this GPU's shared `GpuCallbacks`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn attach_terminal_latch(&self, latch: Arc<crate::render::loss_latch::GpuLossLatch>) {
        self.callbacks.attach_terminal_latch(&self.device, latch);
    }

    /// Samples Windows D3D12 device removal and latches attached terminal latches immediately.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn sample_removal(&self) -> bool {
        if self.removal.removed() {
            self.callbacks.notify_removed();
            true
        } else {
            false
        }
    }

    /// Marks this GPU lost so shared overlays and sibling windows stop using it.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn mark_lost(&self) { self.callbacks.mark_lost(); }
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn bump_error_gen(&self) { self.callbacks.error_gen.fetch_add(1, Ordering::Release); }

    /// Removes one registration of `latch` from this GPU's shared callbacks.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn detach_terminal_latch(&self, latch: &Arc<crate::render::loss_latch::GpuLossLatch>) {
        self.callbacks.detach_terminal_latch(latch);
    }

    /// Marks an upcoming drop of this healthy GPU as intentional ONLY when the caller holds the
    /// final `Arc` (`is_last_arc == true`), after detaching `latch` from this GPU's callbacks.
    /// When other owners still share this `Gpu`, removes only `latch` without setting the
    /// device-wide `clean_drop` flag so sibling `Terminal` windows still catch `Destroyed`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn prepare_clean_drop_for(
        &self,
        latch: &Arc<crate::render::loss_latch::GpuLossLatch>,
        is_last_arc: bool,
    ) {
        self.callbacks.detach_terminal_latch(latch);
        if is_last_arc && !latch.is_failed() {
            self.callbacks.mark_clean_drop();
            if latch.attached_gpus() == 0 {
                latch.detach();
            }
        }
    }

    /// Process-unique key identifying this GPU's device (`Frame::device_key`).
    #[inline]
    #[doc(hidden)] pub fn device_key(&self) -> crate::compose::DeviceKey { self.device_key }

    /// A handle to this GPU's device for worker threads, for the frames whose key is `key` (the
    /// renderer drawing them).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn handle(&self, key: crate::compose::DeviceKey) -> crate::compose::GpuHandle {
        crate::compose::GpuHandle::new(Arc::downgrade(&self.lease), self.callbacks.lost_flag(), key)
    }

    /// Captures the owning instance, adapter, and shared callback state for a [`crate::render::Renderer`].
    #[doc(hidden)] pub fn host(&self) -> GpuHost {
        GpuHost {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            outline_gliding: self.outline_gliding,
            callbacks: self.callbacks.clone(),
            lease: Arc::downgrade(&self.lease),
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn lost_flag(&self) -> Arc<AtomicBool> {
        self.callbacks.lost_flag()
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn error_gen(&self) -> u64 {
        self.callbacks.error_gen()
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn error_gen_flag(&self) -> Arc<AtomicU64> {
        self.callbacks.error_gen_flag()
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn set_web_restore(&self, restore: crate::platform::target_hooks::WebRestoreHook) {
        self.callbacks.set_web_restore(restore);
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn web_canvas_profile(&self) -> crate::platform::target_hooks::WebGpuCanvasProfile {
        self.callbacks.web_canvas_profile()
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[doc(hidden)] pub fn set_web_canvas_profile(&self, profile: crate::platform::target_hooks::WebGpuCanvasProfile) {
        self.callbacks.set_web_canvas_profile(profile);
    }
}

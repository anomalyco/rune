//! Owned-overlay `GpuLossPolicy::Terminal` latch propagation, failure tripping, teardown, and
//! permanent refusal of future GPU/surface creation.

use std::sync::{Arc, Weak, atomic::Ordering};

use super::{Availability, OverlayApp, OverlayCore};
use crate::render::loss_latch::GpuFailureKind;

impl OverlayCore {
    #[inline]
    #[doc(hidden)] pub fn is_terminal_gpu_policy(&self) -> bool {
        self.terminal_loss.is_terminal()
    }

    #[inline]
    #[doc(hidden)] pub fn gpu_loss_failed(&self) -> bool {
        self.terminal_loss.is_failed()
    }

    /// Registers a wake hook on the shared `GpuLossLatch` when connected to the event loop so
    /// a main-window failure wakes this overlay immediately to drop its GPU and hide.
    ///
    /// The hook holds only a `Weak<SharedCore>`, and `TerminalLoss` keeps its
    /// [`WakeGuard`](crate::render::loss_latch::WakeGuard), so closing or dropping the overlay
    /// removes its hook and releases `SharedCore` cleanly.
    #[doc(hidden)] pub fn connect_terminal_gpu_wake(&mut self) {
        self.terminal_loss.disconnect_wake();
        if self.closed || self.shared.is_closed() {
            return;
        }
        let shared = Arc::downgrade(&self.shared);
        self.terminal_loss.connect_wake(move |_| {
            if let Some(shared) = shared.upgrade() {
                shared.wake();
            }
        });
    }

    /// Attaches the shared terminal latch onto `gpu` when the overlay acquires or reuses it.
    #[doc(hidden)] pub fn attach_terminal_gpu_latch(&self, gpu: &crate::render::Gpu) {
        self.terminal_loss.attach_gpu(gpu);
    }

    /// Marks that an overlay frame acquired a live `wgpu::SurfaceTexture`.
    #[inline]
    #[doc(hidden)] pub fn note_frame_texture_acquired(&mut self) {
        self.terminal_loss.note_frame_texture_acquired_direct();
    }

    /// Marks that the overlay frame's `wgpu::SurfaceTexture` was presented or dropped, running
    /// any deferred terminal GPU teardown now that no texture is outstanding.
    #[inline]
    #[doc(hidden)] pub fn note_frame_texture_released(&mut self, app: &mut dyn OverlayApp) {
        if self.terminal_loss.texture_released() {
            self.enter_terminal_gpu_loss(app);
        }
    }

    /// Debug self-check at every overlay surface teardown or reconfiguration point: no
    /// `SurfaceTexture` acquired from this overlay's surface may still be alive.
    #[inline]
    #[doc(hidden)] pub fn assert_no_live_frame_texture(&self) {
        debug_assert!(
            std::thread::panicking() || !self.terminal_loss.has_live_texture(),
            "overlay surface teardown or reconfiguration while a SurfaceTexture is still alive",
        );
    }

    fn request_terminal_teardown(&mut self, app: &mut dyn OverlayApp) {
        if self.terminal_loss.loss_noticed() {
            self.enter_terminal_gpu_loss(app);
        }
    }

    /// Samples `self.gpu` (including Windows D3D12 removal) and tears down the overlay if the
    /// shared latch has tripped. Returns `true` when permanently latched.
    ///
    /// Fast path for `GpuLossPolicy::Recover`: single branch, zero atomics, returns `false`.
    #[doc(hidden)] pub fn poll_terminal_gpu_loss(&mut self, app: &mut dyn OverlayApp) -> bool {
        if self.terminal_loss.sample(self.gpu.as_deref()) {
            self.request_terminal_teardown(app);
            return true;
        }
        false
    }

    /// Polls `self.gpu` once under `Terminal` so any synchronous validation or device-lost
    /// callback produced by encoding, `Compositor::features()`, or submission runs before the
    /// next GPU boundary. Treats `PollFailed::Lost` as real device loss rather than ignoring it.
    #[doc(hidden)] pub fn poll_device_for_terminal_loss(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !self.is_terminal_gpu_policy() {
            return false;
        }
        self.terminal_loss.poll_device(self.gpu.as_deref());
        self.poll_terminal_gpu_loss(app)
    }

    /// Trips the app's shared terminal latch from an overlay GPU failure (preserving any earlier
    /// first reason) and tears down this overlay immediately. Only real `DeviceLost`/`DeviceRemoved`
    /// marks the shared `Gpu` lost; overlay-local `SurfaceFailed`/`InitFailed` leave a healthy
    /// shared `Gpu` usable by sibling `Recover` windows.
    #[doc(hidden)] pub fn latch_terminal_loss_latch(
        &mut self,
        app: &mut dyn OverlayApp,
        kind: GpuFailureKind,
        reason: impl Into<String>,
    ) {
        self.terminal_loss.record(self.gpu.as_deref(), kind, reason);
        self.request_terminal_teardown(app);
    }

    /// Tears down an owned overlay once its shared terminal latch has failed: drops GPU and
    /// renderer, calls `release_compositor_gpu()`, clears `gpu_pool` if it still points at the
    /// failed GPU, hides and releases the native surface, records `failure()`, and marks
    /// `Availability::Unavailable` (notifying `on_availability` once).
    #[doc(hidden)] pub fn enter_terminal_gpu_loss(&mut self, app: &mut dyn OverlayApp) {
        self.assert_no_live_frame_texture();
        let reason = self.terminal_loss.reason().unwrap_or_else(|| "the GPU device was lost".into());
        let had_gpu = self.gpu.is_some() || self.renderer.is_some();
        if let Some(gpu) = self.gpu.take() {
            self.terminal_loss.detach_gpu(&gpu);
            if gpu.is_lost() && self.gpu_pool.borrow().upgrade().is_some_and(|p| Arc::ptr_eq(&p, &gpu)) {
                *self.gpu_pool.borrow_mut() = Weak::default();
            }
        } else if self.gpu_pool.borrow().upgrade().is_some_and(|p| p.is_lost()) {
            *self.gpu_pool.borrow_mut() = Weak::default();
        }
        self.renderer = None;
        crate::overlay::surface::clear_detached_render_tier(app.rt_mut());
        self.retire.clear();
        let entered = self.terminal_loss.entered();
        if had_gpu || !entered {
            app.release_compositor_gpu();
        }
        let needs_refuse = !entered
            || self.surface.live().is_some()
            || self.surface.parked().is_some()
            || self.has_pending_layer()
            || self.presence.shown()
            || self.shared.availability.load(Ordering::Acquire) != Self::availability_code(Availability::Unavailable)
            || crate::sync::lock_unpoisoned(&self.shared.failure).is_none();
        self.terminal_loss.enter();
        #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
        app.rt_mut().paint.set_native_materials(false);
        #[cfg(any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material")))]
        app.rt_mut().paint.set_windows_acrylic_materials(false);
        self.on_explicit_hide(app);
        self.close_after_hidden(app);
        self.close_after_presented(app);
        self.close_after_committed(app);
        if needs_refuse {
            self.surface_refused(app, reason);
        }
        self.dirty = false;
        self.idle = true;
        self.reset_frame_hold();
    }
}

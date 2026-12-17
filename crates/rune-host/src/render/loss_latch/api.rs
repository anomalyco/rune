//! App-level entry points for [`GpuLossPolicy`]: [`App::gpu_loss_policy`](crate::App::gpu_loss_policy)
//! and [`AppHandle::warm_gpu_with`](crate::AppHandle::warm_gpu_with).

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use super::GpuLossLatch;
use super::GpuLossPolicy;

impl<S: 'static> crate::App<S> {
    /// Sets how this app's window and owned overlays respond to GPU device loss or uncaptured GPU
    /// errors ([`GpuLossPolicy`]).
    ///
    /// Defaults to [`GpuLossPolicy::Recover`]: Rune uses Chromium-style bounded recovery (retry,
    /// hardware-to-software fallback, then give up while allowing reopen). Pass
    /// [`GpuLossPolicy::Terminal`] when an embedded renderer owns device-bound resources that
    /// cannot silently migrate to a replacement GPU: Rune latches the first failure permanently,
    /// keeps an open window on its last presented frame with input frozen and close/quit paths
    /// working, publishes the reason to [`AppHandle::window_error`](crate::AppHandle::window_error),
    /// wakes [`AppSpec::poll`](crate::AppSpec::poll) once so the app can update the window title or
    /// exit, stops owned overlays from creating or using a device, and refuses all future device
    /// replacements (including on reopen).
    ///
    /// Applies to owned overlays registered via [`App::overlay`](Self::overlay) regardless of call
    /// order.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, GpuLossPolicy, el};
    ///
    /// let spec = AppSpec::new("Terminal", (960.0, 640.0), || (), |_, _| el());
    /// let app = App::new(spec).gpu_loss_policy(GpuLossPolicy::Terminal);
    /// let handle = app.handle(); // inspect handle.window_error() after the one-shot poll wake
    /// let _ = handle;
    /// app.run();
    /// ```
    pub fn gpu_loss_policy(mut self, policy: GpuLossPolicy) -> Self {
        self.gpu_loss_policy = policy;
        #[cfg(not(target_arch = "wasm32"))]
        {
            match policy {
                GpuLossPolicy::Terminal => {
                    let latch = self
                        .gpu_loss_latch
                        .get_or_insert_with(|| {
                            let latch = GpuLossLatch::new();
                            let shared = Arc::downgrade(&self.shared.core);
                            latch.add_wake(Arc::new(move |reason| {
                                if let Some(shared) = shared.upgrade() {
                                    shared.set_window_error(Some(reason.to_owned()));
                                }
                            }));
                            latch
                        })
                        .clone();
                    self.shared.core.set_gpu_loss_latch(Some(Arc::clone(&latch)));
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    for overlay in &mut self.overlays {
                        overlay.set_gpu_loss_latch(Some(Arc::clone(&latch)));
                    }
                }
                GpuLossPolicy::Recover => {
                    self.gpu_loss_latch = None;
                    self.shared.core.set_gpu_loss_latch(None);
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    for overlay in &mut self.overlays {
                        overlay.set_gpu_loss_latch(None);
                    }
                }
            }
        }
        self
    }
}

impl<S: 'static> crate::AppHandle<S> {
    /// App-attributed form of [`crate::warm_gpu_with`] on Windows and Linux (no-op on macOS and
    /// `wasm32`).
    ///
    /// Under [`GpuLossPolicy::Recover`] (the default), behaves like [`crate::warm_gpu_with`]:
    /// warms a GPU device on a background thread and runs `prepare` with the new or live
    /// `wgpu::Device`.
    ///
    /// Under [`GpuLossPolicy::Terminal`], binds this app's failure latch to the warm-up work and
    /// ready device (whether this handle was cloned before or after
    /// [`App::gpu_loss_policy`](crate::App::gpu_loss_policy)): refuses warm-up once latched,
    /// latches the app if device creation, `prepare`, or the parked device fails (instead of
    /// silently discarding the failed device and creating a replacement when a window or overlay
    /// opens), and detaches cleanly on normal linger expiry, discard, or shutdown so clean drops
    /// never falsely trip the latch.
    ///
    /// While a cold warm-up is already running or parked, later calls extend its linger deadline
    /// without replacing the initiating owner or callback.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, GpuLossPolicy, el};
    ///
    /// fn build_embedded_pipelines(_device: &rune::wgpu::Device) {}
    ///
    /// let spec = AppSpec::new("App", (960.0, 640.0), || (), |_, _| el());
    /// let app = App::new(spec).gpu_loss_policy(GpuLossPolicy::Terminal);
    /// let handle = app.handle();
    /// handle.warm_gpu_with(rune::wgpu::Features::empty(), |device| {
    ///     build_embedded_pipelines(device);
    /// });
    /// app.run();
    /// ```
    pub fn warm_gpu_with(
        &self,
        features: rune_gpu::Features,
        prepare: impl FnOnce(&rune_gpu::Device) + Send + 'static,
    ) {
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            let owner = self.shared.core.gpu_loss_latch();
            if owner.as_ref().is_some_and(|l| l.is_failed()) {
                return;
            }
            crate::render::warmup::warm_gpu_with_owner(features, owner, Box::new(prepare));
        }
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let _ = (features, prepare);
    }
}

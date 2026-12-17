use std::sync::{Arc, Weak};

use winit::event_loop::ActiveEventLoop;

use super::{Host, recovery_paint_eligible};
use crate::render::loss_latch::TerminalLoss;

/// Per-window one-shot device-loss wake registration under [`GpuLossPolicy::Recover`](crate::render::loss_latch::GpuLossPolicy::Recover).
///
/// Under [`GpuLossPolicy::Terminal`](crate::render::loss_latch::GpuLossPolicy::Terminal), the window's [`TerminalLoss`] latch already wakes the event
/// loop, so `RecoverLossWake` registers nothing. Binding a new device, hiding or closing the
/// window, releasing or parking the GPU, or dropping the host drops the prior [`RecoverWake`](crate::render::RecoverWake)
/// guard so closed, hidden, or dropped windows never receive spurious wakes from a shared pooled
/// [`Gpu`](crate::render::Gpu).
#[doc(hidden)] pub struct RecoverLossWake {
    shared: Weak<crate::app::SharedCore>,
    hook: Option<crate::render::RecoverWake>,
}

impl RecoverLossWake {
    #[doc(hidden)] pub fn new(shared: &Arc<crate::app::SharedCore>) -> Self {
        Self {
            shared: Arc::downgrade(shared),
            hook: None,
        }
    }

    /// Replaces any prior hook: registers a one-shot `SharedCore::wake_app` hook on `gpu` when
    /// `active` (the window is shown) and the policy is [`GpuLossPolicy::Recover`](crate::render::loss_latch::GpuLossPolicy::Recover).
    #[doc(hidden)] pub fn bind(
        &mut self,
        active: bool,
        terminal_loss: &TerminalLoss,
        gpu: &crate::render::Gpu,
    ) {
        self.hook = None;
        if !active || terminal_loss.is_terminal() {
            return;
        }
        let shared = self.shared.clone();
        self.hook = Some(gpu.add_recover_wake(Arc::new(move || {
            if let Some(shared) = shared.upgrade() {
                shared.wake_app();
            }
        })));
    }

    /// Unregisters any active wake hook from the previously bound device.
    #[doc(hidden)] pub fn disconnect(&mut self) {
        self.hook = None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_armed(&self) -> bool {
        self.hook.is_some()
    }
}

impl Host {
    /// Synchronizes this window's `Recover` device-loss wake hook with its current visibility and
    /// installed GPU: registered only while shown under `Recover` with a live `self.gpu`.
    #[doc(hidden)] pub fn sync_recover_wake(&mut self) {
        match self.gpu.as_ref() {
            Some((gpu, _)) if self.life.shown() => {
                self.recover_wake.bind(true, &self.terminal_loss, gpu);
            }
            _ => self.recover_wake.disconnect(),
        }
    }

    /// Paints a visible Wayland `GpuLossPolicy::Recover` window at turn end while its device is
    /// lost or a replacement has not yet presented and no backoff is pending, so recovery does
    /// not stall behind an unfulfilled `wl_surface.frame` callback armed by `pre_present_notify`.
    #[doc(hidden)] pub fn paint_wayland_recovery_if_due(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: crate::time::Instant,
    ) {
        let Some(w) = &self.win else { return };
        #[cfg(target_os = "linux")]
        let cpu_draws = w.native.mode.cpu_draws();
        #[cfg(not(target_os = "linux"))]
        let cpu_draws = false;
        if recovery_paint_eligible(
            self.wayland,
            self.life,
            !self.is_terminal_gpu_policy(),
            cpu_draws,
            || event_loop.exiting(),
            || {
                w.surface_retries.recovery_paint_due(
                    self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost()),
                    w.backoff.waiting(now),
                )
            },
            || w.minimized(),
        ) {
            self.paint(event_loop);
            self.publish();
        }
    }
}

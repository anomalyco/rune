//! Pull-based deterministic headless frame stepper ([`HeadlessStepper`]) and its supporting raw
//! RGBA, timing, shutter accumulation, and GPU-sink types.
//!
//! Kept under `crate::app` (and re-exported by `crate::tooling::headless`) so
//! `App::headless_stepper` and `App::headless_stepper_with_gpu` have zero upward dependency on
//! `crate::tooling`.

#[cfg(any(feature = "tooling", feature = "devtools", test))]
use std::sync::Arc;

#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) mod gpu_sink;
pub(crate) mod rgba;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) mod shutter;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) mod stepper;
#[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
pub(crate) mod stepper {
    mod stub;
    pub use stub::HeadlessStepper;
}
pub(crate) mod timings;

pub(crate) use rgba::HeadlessStepperConfig;
pub(crate) use stepper::HeadlessStepper;

/// Bound on extra zero-dt layout-callback passes `--settle` runs at the capture frame.
pub(crate) const SETTLE_PASSES: usize = 3;

/// Computes physical pixel dimensions for `size` at `scale`, clamped to `1..=max_dim`.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn clamped_dims_px(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    let max = max_dim.max(1);
    let w = ((size.0 * scale).round() as u32).max(1);
    let h = ((size.1 * scale).round() as u32).max(1);
    (w.min(max), h.min(max))
}

/// Type-erased BT.2020 PQ/HLG fullscreen encode pass supplied by
/// `crate::tooling::headless::hdr_encode::HdrEncodePass`.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) trait HdrEncoder {
    fn encode(
        &self,
        device: &rune_gpu::Device,
        encoder: &mut rune_gpu::CommandEncoder,
        source_view: &rune_gpu::TextureView,
        target_view: &rune_gpu::TextureView,
    );
}

#[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
#[derive(Clone, Default)]
pub(crate) struct HeadlessWake;

#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[derive(Clone, Default)]
pub(crate) struct HeadlessWake(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

#[cfg(any(feature = "tooling", feature = "devtools", test))]
impl HeadlessWake {
    pub(crate) fn waker(&self) -> crate::runtime::Waker {
        let inner = self.0.clone();
        Arc::new(move || {
            let (lock, cvar) = &*inner;
            let Ok(mut notified) = lock.lock() else { return };
            *notified = true;
            drop(notified);
            cvar.notify_one();
        })
    }

    /// Waits up to `dur` for a wake notification, returning `true` when woken by a
    /// notification (including one already pending) and `false` on timeout or a zero wait
    /// with no pending notification.
    pub(crate) fn wait_timeout(&self, dur: std::time::Duration) -> bool {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return false };
        if *notified {
            *notified = false;
            return true;
        }
        if dur.is_zero() {
            return false;
        }
        let Ok((mut guard, _)) = cvar.wait_timeout(notified, dur) else { return false };
        std::mem::replace(&mut *guard, false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn wait_indefinitely(&self) {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return };
        while !*notified {
            let Ok(guard) = cvar.wait(notified) else { return };
            notified = guard;
        }
        *notified = false;
    }
}

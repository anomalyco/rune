//! Pull-based deterministic headless frame stepper ([`HeadlessStepper`]) and its supporting raw
//! RGBA, timing, shutter accumulation, and GPU-sink types.
//!
//! Kept under `crate::app` (and re-exported by `crate::tooling::headless`) so
//! `App::headless_stepper` and `App::headless_stepper_with_gpu` have zero upward dependency on
//! `crate::tooling`.

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
use std::sync::Arc;

// Route browser `wasm32-unknown-unknown` builds that only enable default `devtools` to the
// uninhabited `stepper/stub` (matching `rune-devtools::tooling::headless`), keeping native,
// WASI, `tooling`, `hot`, `test`, and `test-hooks` builds on the full stepper modules.
// `HdrEncoder`, `HeadlessWake`, and `clamped_dims_px` stay on the wider `devtools` gate for
// `ToolingHooks` and `rune-devtools` re-exports.
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(feature = "devtools", not(all(target_arch = "wasm32", target_os = "unknown"))),
    test,
    feature = "test-hooks",
))]
#[doc(hidden)] pub mod gpu_sink;
#[doc(hidden)] pub mod rgba;
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(feature = "devtools", not(all(target_arch = "wasm32", target_os = "unknown"))),
    test,
    feature = "test-hooks",
))]
#[doc(hidden)] pub mod shutter;
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(feature = "devtools", not(all(target_arch = "wasm32", target_os = "unknown"))),
    test,
    feature = "test-hooks",
))]
#[doc(hidden)] pub mod stepper;
#[cfg(not(any(
    feature = "tooling",
    feature = "hot",
    all(feature = "devtools", not(all(target_arch = "wasm32", target_os = "unknown"))),
    test,
    feature = "test-hooks",
)))]
#[doc(hidden)] pub mod stepper {
    mod stub;
    pub use stub::HeadlessStepper;
}
#[doc(hidden)] pub mod timings;

#[doc(hidden)] pub use rgba::HeadlessStepperConfig;
#[doc(hidden)] pub use stepper::HeadlessStepper;

/// Bound on extra zero-dt layout-callback passes `--settle` runs at the capture frame.
#[doc(hidden)] pub const SETTLE_PASSES: usize = 3;

/// Computes physical pixel dimensions for `size` at `scale`, clamped to `1..=max_dim`.
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clamped_dims_px(size: (f32, f32), scale: f32, max_dim: u32) -> (u32, u32) {
    let max = max_dim.max(1);
    let w = ((size.0 * scale).round() as u32).max(1);
    let h = ((size.1 * scale).round() as u32).max(1);
    (w.min(max), h.min(max))
}

/// Type-erased BT.2020 PQ/HLG fullscreen encode pass supplied by
/// `crate::tooling::headless::hdr_encode::HdrEncodePass`.
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub trait HdrEncoder {
    fn encode(
        &self,
        device: &rune_gpu::Device,
        encoder: &mut rune_gpu::CommandEncoder,
        source_view: &rune_gpu::TextureView,
        target_view: &rune_gpu::TextureView,
    );
}

#[cfg(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[derive(Clone, Default)]
#[doc(hidden)] pub struct HeadlessWake;

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[derive(Clone, Default)]
#[doc(hidden)] pub struct HeadlessWake(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
impl HeadlessWake {
    #[doc(hidden)] pub fn waker(&self) -> crate::runtime::Waker {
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
    #[doc(hidden)] pub fn wait_timeout(&self, dur: std::time::Duration) -> bool {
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
    #[doc(hidden)] pub fn wait_indefinitely(&self) {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return };
        while !*notified {
            let Ok(guard) = cvar.wait(notified) else { return };
            notified = guard;
        }
        *notified = false;
    }
}

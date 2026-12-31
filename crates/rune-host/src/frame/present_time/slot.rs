//! Lock-free single-drawable `MTLDrawable.presentedTime` slot for correlating off-thread stall
//! frames with the scanout instant actually shown on screen.

#![cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]

use std::sync::atomic::{AtomicU64, Ordering};

use super::metal_presented_instant;
use crate::time::Instant;

const PENDING_BITS: u64 = 0;
/// Sentinel for a drawable Metal skipped (`presentedTime <= 0.0` or non-finite). `u64::MAX` is a
/// NaN bit pattern, so no positive finite `f64` can collide with it.
const DISCARDED_BITS: u64 = u64::MAX;

/// Observed presentation state of a single drawable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotState {
    /// Metal has not invoked `addPresentedHandler:` yet.
    Pending,
    /// Metal skipped the drawable (`presentedTime <= 0.0` or non-finite).
    Discarded,
    /// Metal reported scanout at this instant.
    Presented(Instant),
}

/// Lock-free atomic cell holding a single drawable's `MTLDrawable.presentedTime` (in
/// `CACurrentMediaTime` seconds).
#[derive(Debug, Default)]
pub(crate) struct PresentedTimeSlot(AtomicU64);

impl PresentedTimeSlot {
    /// Stores a raw `MTLDrawable.presentedTime` value (host seconds).
    #[inline]
    pub(crate) fn record(&self, presented_time: f64) {
        let bits = if presented_time.is_finite() && presented_time > 0.0 {
            presented_time.to_bits()
        } else {
            DISCARDED_BITS
        };
        self.0.store(bits, Ordering::Release);
    }

    /// Reads the slot using an injected `(now, media_now)` clock (only queried once presented).
    #[inline]
    pub(crate) fn read_with(&self, clock: impl FnOnce() -> (Instant, f64)) -> SlotState {
        match self.0.load(Ordering::Acquire) {
            PENDING_BITS => SlotState::Pending,
            DISCARDED_BITS => SlotState::Discarded,
            bits => {
                let (now, media_now) = clock();
                match metal_presented_instant(now, media_now, f64::from_bits(bits)) {
                    Some(at) => SlotState::Presented(at),
                    None => SlotState::Discarded,
                }
            }
        }
    }
}

/// Reads `(Instant::now(), CACurrentMediaTime())` for converting [`PresentedTimeSlot`] values.
#[cfg(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop")))]
#[inline]
pub(crate) fn media_clock() -> (Instant, f64) {
    super::metal::media_clock()
}

/// Attaches a public `-[MTLDrawable addPresentedHandler:]` callback to `texture` before
/// presentation so `slot` receives the drawable's actual `presentedTime` without waking the main
/// run loop or swizzling the `CAMetalLayer`.
#[cfg(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop")))]
#[allow(unsafe_code)]
pub(crate) fn attach(
    texture: &rune_gpu::SurfaceTexture,
    slot: std::sync::Arc<PresentedTimeSlot>,
) -> bool {
    use rune_objc::RcBlock;
    use rune_objc::metal::MTLDrawable;
    use std::ptr::NonNull;

    crate::gpu::with_drawable(texture, |drawable| {
        let raw = NonNull::from(drawable);
        // Captures only `Arc<PresentedTimeSlot>` (align 8), so closure alignment is <= 16.
        let handler: RcBlock<dyn Fn(NonNull<MTLDrawable>)> =
            RcBlock::new(move |d: NonNull<MTLDrawable>| {
                // SAFETY: Metal passes a live `MTLDrawable` for the duration of the handler.
                let at = unsafe { d.as_ref() }.presented_time();
                slot.record(at);
            });
        // SAFETY: `with_drawable` borrows a live `CAMetalDrawable` (conforming to `MTLDrawable`)
        // held by `texture` prior to `presentDrawable:`; Metal copies the `'static` block.
        unsafe {
            raw.cast::<MTLDrawable>()
                .as_ref()
                .add_presented_handler(handler.as_ptr());
        }
    })
    .is_some()
}

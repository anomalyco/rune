//! Coalesced, generation-scoped Metal frame-slot completion wake for macOS windows.
//!
//! When a non-transactional `MetalSurface::get_current_texture()` yields `SlotBusy` (for example on
//! a 60 Hz double-buffered display with 1 in-flight GPU slot), `MetalSurface` arms an off-thread
//! completion waiter that invokes this wake callback as soon as the oldest in-flight frame retires.
//! Scoping each callback to a monotonic surface generation ensures wakes from a reconfigured,
//! replaced, or dropped surface are ignored, while an atomic latch coalesces duplicate signals
//! into a single `WakeEvent::FrameSlot`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::time::Instant;

/// The display-link opportunity saved when `acquire()` yielded to GPU-slot pressure so the
/// completion wake can retry the same refresh slot without waiting for the next tick or allowing
/// duplicate submissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct PendingSlotRetry {
    /// Target presentation time originally granted for the contended attempt (`None` for
    /// immediate `Now` / `UrgentNow` or unpaced frames).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window) target: Option<Instant>,
    /// Whether the contended attempt had consumed one-shot urgent frame admission.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window) urgent: bool,
    /// Surface generation active when the retry was recorded.
    pub(in crate::window) generation: u64,
}

struct SharedWake {
    /// Active surface generation (`0` when detached or dropped).
    generation: AtomicU64,
    /// Coalesces off-thread completions into at most one queued `WakeEvent::FrameSlot` until the
    /// main thread consumes it.
    pending_wake: AtomicBool,
}

/// Per-window controller for `MetalSurface::set_frame_slot_wake`.
pub(in crate::window) struct MetalSlotWake {
    shared: Arc<SharedWake>,
    send: Arc<dyn Fn() + Send + Sync>,
    generation: u64,
    retry: Option<PendingSlotRetry>,
    active_retry: Option<PendingSlotRetry>,
}

impl MetalSlotWake {
    pub(in crate::window) fn new(send: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            shared: Arc::new(SharedWake {
                generation: AtomicU64::new(0),
                pending_wake: AtomicBool::new(false),
            }),
            send,
            generation: 0,
            retry: None,
            active_retry: None,
        }
    }

    /// Advances the surface generation, clears stale pending retries, and returns a coalesced
    /// off-thread wake callback bound strictly to the new generation.
    pub(in crate::window) fn bind(&mut self) -> Arc<dyn Fn() + Send + Sync> {
        let next = self.generation.wrapping_add(1);
        let generation = if next == 0 { 1 } else { next };
        self.generation = generation;
        self.retry = None;
        self.active_retry = None;
        self.shared.generation.store(generation, Ordering::Release);
        self.shared.pending_wake.store(false, Ordering::Release);

        let shared = Arc::clone(&self.shared);
        let send = Arc::clone(&self.send);
        Arc::new(move || {
            if shared.generation.load(Ordering::Acquire) != generation {
                return;
            }
            if !shared.pending_wake.swap(true, Ordering::AcqRel) {
                send();
            }
        })
    }

    /// Invalidates the active generation and clears all pending retry state so in-flight
    /// completion callbacks from a prior surface cannot wake this window.
    pub(in crate::window) fn detach(&mut self) {
        self.generation = 0;
        self.retry = None;
        self.active_retry = None;
        self.shared.generation.store(0, Ordering::Release);
        self.shared.pending_wake.store(false, Ordering::Release);
    }

    /// Binds this wake controller to a newly attached macOS Metal surface. Leaves the controller
    /// detached when `surface` is not backed by Rune's native Metal backend.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn attach_surface(&mut self, surface: &wgpu::Surface<'_>) {
        let cb = self.bind();
        if !crate::gpu::set_frame_slot_wake(surface, Some(cb)) {
            self.detach();
        }
    }

    /// Rebinds on surface reconfigure so any pre-reconfigure completion wake is ignored.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn reconfigure_surface(&mut self, surface: &wgpu::Surface<'_>) {
        self.attach_surface(surface);
    }

    /// Detaches and clears any registered wake callback on `surface` before replace or drop.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn detach_surface(&mut self, surface: Option<&wgpu::Surface<'_>>) {
        self.detach();
        if let Some(surface) = surface {
            drop(crate::gpu::set_frame_slot_wake(surface, None));
        }
    }

    /// Records a contended acquire attempt so the incoming `WakeEvent::FrameSlot` retries this
    /// surface generation (unless a fallback display-link tick succeeds first).
    pub(in crate::window) fn note_slot_busy(&mut self, target: Option<Instant>, urgent: bool) {
        if self.generation != 0 {
            self.retry = Some(PendingSlotRetry {
                target,
                urgent,
                generation: self.generation,
            });
        }
    }

    /// Clears any pending slot retry after a drawable was successfully acquired.
    pub(in crate::window) fn note_acquired(&mut self) {
        self.retry = None;
        self.active_retry = None;
    }

    /// Clears pending retry state on hard stop (occlusion, hide, minimize, backoff, device loss).
    pub(in crate::window) fn clear_retry(&mut self) {
        self.retry = None;
        self.active_retry = None;
        self.shared.pending_wake.store(false, Ordering::Release);
    }

    /// Consumes a queued `WakeEvent::FrameSlot` on the main thread, returning the pending retry
    /// only when it matches the live surface generation and has not already been satisfied.
    pub(in crate::window) fn take_wake(&mut self) -> Option<PendingSlotRetry> {
        self.shared.pending_wake.store(false, Ordering::Release);
        let retry = self.retry.take()?;
        (self.generation != 0 && retry.generation == self.generation).then_some(retry)
    }

    /// Stages a consumed retry for the synchronous `Host::redraw()` driven by `WakeEvent::FrameSlot`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window) fn stage_active_retry(&mut self, retry: PendingSlotRetry) {
        self.active_retry = Some(retry);
    }

    /// Takes the staged retry inside `WindowFrame::gate()`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window) fn take_active_retry(&mut self) -> Option<PendingSlotRetry> {
        self.active_retry.take()
    }

    /// Clears any unconsumed staged retry after `Host::redraw()` returns.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(in crate::window) fn clear_active_retry(&mut self) {
        self.active_retry = None;
    }

    #[cfg(test)]
    pub(in crate::window) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(in crate::window) fn is_waiting(&self) -> bool {
        self.retry.is_some()
    }
}

impl Drop for MetalSlotWake {
    fn drop(&mut self) {
        self.shared.generation.store(0, Ordering::Release);
        self.shared.pending_wake.store(false, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "slot_wake_tests.rs"]
mod tests;

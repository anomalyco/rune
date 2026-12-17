//! Coalesced, generation- and ticket-scoped Metal frame-slot completion wake for macOS windows.
//!
//! When a non-transactional `MetalSurface::get_current_texture()` yields `SlotBusy` (for example on
//! a 60 Hz double-buffered display with 1 in-flight GPU slot), `MetalSurface` arms an off-thread
//! completion waiter that invokes this wake callback as soon as the oldest in-flight frame retires.
//! Each surface binding owns an isolated latch and strictly monotonic (never reused) generation
//! and retry ticket counters:
//! - Stale off-thread callbacks from detached, reconfigured, or dropped surfaces see a zeroed
//!   latch and can never touch or poison a newer surface generation's latch.
//! - Each queued `WakeEvent::FrameSlot(slot, ticket)` carries the exact monotonic ticket it woke
//!   for and is validated BEFORE clearing or advancing retry state, so an older event arriving
//!   after a rebind, acquire, or hard stop is a pure no-op.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::time::Instant;

/// Allocates the next strictly monotonic non-zero identifier (`0` is reserved for detached state).
#[inline]
fn next_nonzero(counter: &mut u64) -> u64 {
    let value = *counter;
    let next = value.wrapping_add(1);
    *counter = if next == 0 { 1 } else { next };
    value
}

/// The display-link opportunity saved when `acquire()` yielded to GPU-slot pressure so the
/// completion wake can retry the same refresh slot without waiting for the next tick or allowing
/// duplicate submissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PendingSlotRetry {
    /// Target presentation time originally granted for the contended attempt (`None` for
    /// immediate `Now` / `UrgentNow` or unpaced frames).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub target: Option<Instant>,
    /// Whether the contended attempt had consumed one-shot urgent frame admission.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub urgent: bool,
    /// Strictly monotonic surface generation active when the retry was recorded.
    #[doc(hidden)] pub generation: u64,
    /// Strictly monotonic retry ticket active when the retry was recorded.
    #[doc(hidden)] pub ticket: u64,
}

/// Per-generation off-thread wake latch. Replacing, detaching, or dropping a surface zeroes
/// `active_ticket` and drops the controller's handle to this latch, so callbacks from an older
/// surface generation can never touch or poison a newer generation's latch.
#[doc(hidden)] pub struct GenLatch {
    /// Active retry ticket for this surface generation (`0` when detached, replaced, or dropped).
    active_ticket: Arc<AtomicU64>,
    /// Largest ticket for which this latch already enqueued a `WakeEvent::FrameSlot`.
    /// Monotonic CAS (`prev < armed_ticket`) coalesces duplicate signals while ensuring a
    /// preempted older completion can never block a newer ticket.
    latched_ticket: AtomicU64,
}

/// Generation-scoped wake binding returned by [`MetalSlotWake::bind`].
///
/// Capturing the active ticket at arm time pins every off-thread completion to the ticket it
/// armed on, so a completion leaving the waiter before a subsequent acquire advances the ticket
/// can never read or consume a newer retry on the same surface.
#[derive(Clone)]
#[doc(hidden)] pub struct SlotWakeBinding {
    active_ticket: Arc<AtomicU64>,
    #[doc(hidden)] pub wake: Arc<dyn Fn(u64) + Send + Sync>,
}

impl SlotWakeBinding {
    /// Captures the live ticket at arm time (mirroring `MetalSurface`'s `PaceWake::arm`).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn arm(&self) -> ArmedSlotWake {
        ArmedSlotWake {
            ticket: self.active_ticket.load(Ordering::Acquire),
            wake: Arc::clone(&self.wake),
        }
    }

    #[cfg(target_os = "macos")]
    fn into_parts(self) -> (Arc<AtomicU64>, Arc<dyn Fn(u64) + Send + Sync>) {
        (self.active_ticket, self.wake)
    }
}

/// Arm-time snapshot of a [`SlotWakeBinding`] carrying the exact ticket it armed on.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone)]
#[doc(hidden)] pub struct ArmedSlotWake {
    #[doc(hidden)] pub ticket: u64,
    #[doc(hidden)] pub wake: Arc<dyn Fn(u64) + Send + Sync>,
}

#[cfg(any(test, feature = "test-hooks"))]
impl ArmedSlotWake {
    #[doc(hidden)] pub fn fire(&self) {
        (self.wake)(self.ticket);
    }
}

/// Per-window controller for `MetalSurface::set_frame_slot_wake`.
#[doc(hidden)] pub struct MetalSlotWake {
    #[doc(hidden)] pub current: Option<Arc<GenLatch>>,
    #[doc(hidden)] pub send: Arc<dyn Fn(u64) + Send + Sync>,
    /// Active surface generation (`0` when detached).
    #[doc(hidden)] pub generation: u64,
    /// Strictly monotonic counter for surface generations (never reset on `detach()`).
    #[doc(hidden)] pub next_generation: u64,
    /// Active retry ticket (`0` when detached).
    #[doc(hidden)] pub ticket: u64,
    /// Strictly monotonic counter for retry tickets (never reset on `detach()`).
    #[doc(hidden)] pub next_ticket: u64,
    #[doc(hidden)] pub retry: Option<PendingSlotRetry>,
    #[doc(hidden)] pub active_retry: Option<PendingSlotRetry>,
}

impl MetalSlotWake {
    #[doc(hidden)] pub fn new(send: Arc<dyn Fn(u64) + Send + Sync>) -> Self {
        Self {
            current: None,
            send,
            generation: 0,
            next_generation: 1,
            ticket: 0,
            next_ticket: 1,
            retry: None,
            active_retry: None,
        }
    }

    fn invalidate_current_latch(&mut self) {
        if let Some(old) = self.current.take() {
            old.active_ticket.store(0, Ordering::Release);
        }
    }

    fn advance_ticket(&mut self) {
        let Some(latch) = self.current.as_ref() else {
            self.ticket = 0;
            return;
        };
        let ticket = next_nonzero(&mut self.next_ticket);
        self.ticket = ticket;
        latch.active_ticket.store(ticket, Ordering::Release);
    }

    /// Allocates a fresh, never-reused surface generation and retry ticket, invalidates any prior
    /// surface generation's latch, clears stale pending retries, and returns a coalesced
    /// off-thread wake binding whose ticket is captured at arm time.
    #[doc(hidden)] pub fn bind(&mut self) -> SlotWakeBinding {
        self.invalidate_current_latch();
        let generation = next_nonzero(&mut self.next_generation);
        let ticket = next_nonzero(&mut self.next_ticket);
        self.generation = generation;
        self.ticket = ticket;
        self.retry = None;
        self.active_retry = None;

        let active_ticket = Arc::new(AtomicU64::new(ticket));
        let latch = Arc::new(GenLatch {
            active_ticket: Arc::clone(&active_ticket),
            latched_ticket: AtomicU64::new(0),
        });
        self.current = Some(Arc::clone(&latch));
        let send = Arc::clone(&self.send);
        let wake: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |armed_ticket| {
            if armed_ticket == 0 || latch.active_ticket.load(Ordering::Acquire) != armed_ticket {
                return;
            }
            let mut prev = latch.latched_ticket.load(Ordering::Acquire);
            loop {
                if prev >= armed_ticket {
                    return;
                }
                match latch.latched_ticket.compare_exchange_weak(
                    prev,
                    armed_ticket,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        send(armed_ticket);
                        return;
                    }
                    Err(observed) => prev = observed,
                }
            }
        });
        SlotWakeBinding { active_ticket, wake }
    }

    /// Invalidates the active generation and clears all pending retry state without resetting the
    /// monotonic generation or ticket counters so in-flight callbacks and queued wakes from a
    /// prior surface can never match a later rebind.
    #[doc(hidden)] pub fn detach(&mut self) {
        self.invalidate_current_latch();
        self.generation = 0;
        self.ticket = 0;
        self.retry = None;
        self.active_retry = None;
    }

    /// Binds this wake controller to a newly attached macOS Metal surface. Leaves the controller
    /// detached when `surface` is not backed by Rune's native Metal backend.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn attach_surface(&mut self, surface: &rune_gpu::Surface<'_>) {
        let (ticket, wake) = self.bind().into_parts();
        if !crate::gpu::set_frame_slot_wake_ticketed(surface, ticket, wake) {
            self.detach();
        }
    }

    /// Rebinds on surface reconfigure so any pre-reconfigure completion wake is ignored.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn reconfigure_surface(&mut self, surface: &rune_gpu::Surface<'_>) {
        self.attach_surface(surface);
    }

    /// Detaches and clears any registered wake callback on `surface` before replace or drop.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn detach_surface(&mut self, surface: Option<&rune_gpu::Surface<'_>>) {
        self.detach();
        if let Some(surface) = surface {
            let _ = crate::gpu::set_frame_slot_wake(surface, None);
        }
    }

    /// Records a contended acquire attempt so the incoming `WakeEvent::FrameSlot(_, ticket)`
    /// retries this surface generation and ticket (unless a fallback display-link tick succeeds
    /// first).
    #[doc(hidden)] pub fn note_slot_busy(&mut self, target: Option<Instant>, urgent: bool) {
        if self.generation != 0 && self.ticket != 0 {
            self.retry = Some(PendingSlotRetry {
                target,
                urgent,
                generation: self.generation,
                ticket: self.ticket,
            });
        }
    }

    /// Clears any pending slot retry after a drawable was successfully acquired and advances the
    /// active ticket so any already-queued wake from before acquisition is ignored.
    #[doc(hidden)] pub fn note_acquired(&mut self) {
        self.retry = None;
        self.active_retry = None;
        if self.generation != 0 {
            self.advance_ticket();
        }
    }

    /// Clears pending retry state on hard stop (occlusion, hide, minimize, backoff, device loss)
    /// and advances the active ticket so already-queued wakes from before the stop are ignored.
    #[doc(hidden)] pub fn clear_retry(&mut self) {
        self.retry = None;
        self.active_retry = None;
        if self.generation != 0 {
            self.advance_ticket();
        }
    }

    /// Validates a queued `WakeEvent::FrameSlot(_, ticket)` on the main thread BEFORE mutating
    /// retry or latch state, returning the pending retry only when `ticket` matches the live
    /// surface generation's active ticket.
    #[doc(hidden)] pub fn take_wake(&mut self, ticket: u64) -> Option<PendingSlotRetry> {
        if ticket == 0 || self.generation == 0 || ticket != self.ticket {
            return None;
        }
        let retry = self
            .retry
            .take()
            .filter(|r| r.generation == self.generation && r.ticket == ticket);
        self.advance_ticket();
        retry
    }

    /// Stages a consumed retry for the synchronous `Host::redraw()` driven by `WakeEvent::FrameSlot`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn stage_active_retry(&mut self, retry: PendingSlotRetry) {
        self.active_retry = Some(retry);
    }

    /// Takes the staged retry inside `WindowFrame::gate()`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn take_active_retry(&mut self) -> Option<PendingSlotRetry> {
        self.active_retry.take()
    }

    /// Clears any unconsumed staged retry after `Host::redraw()` returns.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn clear_active_retry(&mut self) {
        self.active_retry = None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn ticket(&self) -> u64 {
        self.ticket
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_waiting(&self) -> bool {
        self.retry.is_some()
    }
}

impl Drop for MetalSlotWake {
    fn drop(&mut self) {
        self.invalidate_current_latch();
    }
}

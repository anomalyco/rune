//! Windows: when a window's or an overlay's swap chain can take its next frame. It holds at most
//! one frame the compositor hasn't shown (`FRAME_LATENCY`), and its waitable object is signalled
//! when it can take another. wgpu doesn't wait on it
//! (`Dx12UseFrameLatencyWaitableObject::DontWait`): a frame that blocked in `acquire` would be
//! built from the input that came before the wait, and the input that came during it would wait a
//! frame more. Instead a surface that wants a frame while the swap chain is full asks a
//! thread-pool wait to wake the loop when it isn't; the loop then handles every input that came
//! meanwhile, and the frame is built from all of it. Nothing waits, and no thread runs, while the
//! surface draws nothing.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE, WaitForSingleObject,
};

/// How long one registered thread-pool wait lasts before waking the loop to re-check GPU and
/// swap-chain liveness. A timeout alone does not grant a draw: a saturated GPU can hold a healthy
/// swap chain full for seconds or minutes, and drawing anyway would queue frames without bound.
#[cfg(target_os = "windows")]
const WAIT_MS: u32 = 100;

/// Consecutive `WAIT_MS` timeouts (5 s) before granting a single unconfirmed fallback probe draw,
/// in case a swap chain lost a semaphore signal without losing the GPU device.
const INITIAL_PROBE_TIMEOUTS: u32 = 50;

/// Upper bound on extra non-blocking polls used to drain surplus semaphore counts, in case a
/// handle is not a semaphore (such as a manual-reset event in tests).
#[cfg(target_os = "windows")]
const MAX_DRAIN: usize = 64;

#[cfg(target_os = "windows")]
const WAIT_PENDING: u8 = 0;
#[cfg(target_os = "windows")]
const WAIT_SIGNALLED: u8 = 1;
#[cfg(target_os = "windows")]
const WAIT_TIMED_OUT: u8 = 2;

/// Consecutive `WAIT_MS` timeouts required before granting the next unconfirmed fallback draw.
/// Starts at `INITIAL_PROBE_TIMEOUTS` (5 s) and doubles after each probe that still gets no
/// semaphore signal, so prolonged GPU saturation bounds extra queued frames to `O(log T)` instead
/// of growing linearly. Resets to `probes = 0` as soon as the semaphore signals or the slot resets.
pub(crate) fn timeout_budget(probes: u32) -> u32 {
    match 1u32.checked_shl(probes) {
        Some(scale) => INITIAL_PROBE_TIMEOUTS.saturating_mul(scale),
        None => u32::MAX,
    }
}

/// Invokes `wake` inside `catch_unwind` so a Win32 thread-pool wait callback (`came`) never
/// unwinds across `extern "system"`.
pub(crate) fn run_wake_guarded(wake: &(dyn Fn() + Send)) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(wake)) {
        Ok(()) => true,
        Err(_) => {
            eprintln!("rune: swap-chain slot wake callback panicked");
            false
        }
    }
}

/// One surface's swap chain, as the next frame sees it: an app window's or an overlay's.
#[cfg(target_os = "windows")]
#[derive(Default)]
pub(crate) enum Slot {
    /// No frame of ours is queued (none yet, swap chain was reset/replaced, or its waitable
    /// object signalled).
    #[default]
    Free,
    /// A single fallback probe draw was granted after `probes` consecutive timeout budgets expired
    /// with no semaphore signal. Preserves `probes` across `presented` so backoff doubles until a
    /// real signal arrives.
    Probing { probes: u32 },
    /// A frame was presented: the next one waits until the object says the queue has room.
    /// `timeouts` counts `WAIT_MS` waits that timed out for this queued frame; `probes` counts
    /// consecutive unconfirmed fallback draws before it without a semaphore signal.
    Owed { timeouts: u32, probes: u32 },
    /// Owed, and the wait that asks for the next frame is registered (dropping it unregisters it).
    Waiting { wait: Wait, timeouts: u32, probes: u32 },
}

/// What the surface's next frame does (`Slot::take`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Take {
    /// Draw now.
    Draw,
    /// Don't: the registered wait asks for the frame (`WakeEvent::FrameSlot`).
    Later,
}

/// Result of handling a `WakeEvent::FrameSlot` wake (`Slot::came_back`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CameBack {
    /// The waitable object signalled (its count is ours now): draw now.
    Ready,
    /// The wait timed out without a signal: keep backpressure (`Owed`) and re-check GPU and
    /// swap-chain liveness on the gate before re-arming the wait.
    TimedOut,
    /// Consecutive timeouts reached `timeout_budget(probes)` with no signal: allow one fallback
    /// probe draw so a swap chain whose signal was lost can still recover.
    Probe,
    /// The wait returned an unknown or failed outcome: drop the wait (`Free`) and recover with a
    /// conservative non-quiet redraw so `acquire` can inspect the surface and device.
    Failed,
    /// Not waiting, or the current wait has not completed yet (a stale wake from an earlier wait):
    /// leave the active wait undisturbed.
    Stale,
}

#[cfg(target_os = "windows")]
impl CameBack {
    /// Whether this wake belongs to a completed wait and should re-run the frame gate (`Ready`,
    /// `Probe`, and `Failed` draw; `TimedOut` re-checks GPU and swap-chain liveness and re-arms
    /// the wait).
    #[inline]
    pub(crate) const fn should_redraw(self) -> bool {
        !matches!(self, Self::Stale)
    }

    /// Whether the swap chain stayed full past a wait timeout so queued user input should drain in
    /// a zero-draw step without acquiring or presenting a drawable, keeping app state, focus, and
    /// UI Automation current while preserving GPU swap-chain backpressure.
    #[inline]
    pub(crate) const fn should_drain_input(self) -> bool {
        matches!(self, Self::TimedOut)
    }

    /// Whether this wake leaves an existing quiet timer frame eligible for `Gate::QuietTimer`.
    ///
    /// Only a genuine swap-chain signal (`Ready`) or an ignored stale wake (`Stale`) preserves
    /// quiet eligibility; timeout, fallback probe, and failed/unknown wait recovery keep
    /// conservative non-quiet redraws.
    #[inline]
    pub(crate) const fn preserves_quiet_timer(self) -> bool {
        matches!(self, Self::Ready | Self::Stale)
    }

    /// Updates `timer_frame` for this resolved `WakeEvent::FrameSlot` outcome without ever
    /// promoting a non-quiet (`Owed` or `Idle`) frame into a quiet one.
    #[inline]
    pub(crate) fn apply_quiet_timer(self, timer_frame: &mut crate::window::surface::TimerFrame) {
        if !self.preserves_quiet_timer() {
            timer_frame.no_longer_quiet();
        }
    }
}

#[cfg(target_os = "windows")]
impl Slot {
    /// Whether a thread-pool wait is currently registered for swap-chain room.
    pub(crate) fn waiting(&self) -> bool {
        matches!(self, Slot::Waiting { .. })
    }

    /// Takes room on `surface`'s swap chain, polling or waiting on its DX12 waitable object.
    pub(crate) fn take_surface(&mut self, surface: &wgpu::Surface, wake: impl Fn() + Send + 'static) -> Take {
        // SAFETY: the object is the live swap chain's; `Slot` waits on its own duplicated copy.
        let waitable = unsafe { surface.as_hal::<wgpu::hal::api::Dx12>().and_then(|h| h.waitable_handle()) };
        self.take(waitable.map(|h| h.0), wake)
    }

    /// The frame about to draw takes the swap chain's room, or waits for it. `waitable` is the
    /// swap chain's object; `wake` asks the loop for the frame from the thread-pool thread.
    pub(crate) fn take(&mut self, waitable: Option<HANDLE>, wake: impl Fn() + Send + 'static) -> Take {
        self.take_with_timeout(waitable, WAIT_MS, wake)
    }

    pub(crate) fn take_with_timeout(&mut self, waitable: Option<HANDLE>, timeout_ms: u32, wake: impl Fn() + Send + 'static) -> Take {
        match self {
            Slot::Free | Slot::Probing { .. } => Take::Draw,
            // A resize configures the same swap chain again (`ResizeBuffers`): its kernel
            // semaphore and count survive even though wgpu closes its old handle and fetches a new
            // one, so a wait registered on a duplicated handle still wakes, and a frame owed
            // before the configure still waits after it. Only a replaced or lost swap chain starts
            // afresh (`reset`, or `waitable` disappearing).
            Slot::Waiting { .. } => {
                if waitable.is_some() {
                    Take::Later
                } else {
                    *self = Slot::Free;
                    Take::Draw
                }
            }
            Slot::Owed { timeouts, probes } => {
                let (timeouts, probes) = (*timeouts, *probes);
                let Some(object) = waitable else {
                    *self = Slot::Free;
                    return Take::Draw;
                };
                // SAFETY: the swap chain's live object; a zero timeout only polls it (and takes its
                // count when it's signalled).
                match unsafe { WaitForSingleObject(object, 0) } {
                    WAIT_OBJECT_0 => {
                        // A frame drawn without taking the count (after `reset`, or a fallback
                        // probe) leaves a surplus count in the semaphore: drain them so later
                        // frames keep waiting for the compositor. Bounded in case the handle is
                        // not a semaphore.
                        for _ in 0..MAX_DRAIN {
                            // SAFETY: `object` is the swap chain's live waitable handle; zero
                            // timeout polls without blocking.
                            if unsafe { WaitForSingleObject(object, 0) } != WAIT_OBJECT_0 {
                                break;
                            }
                        }
                        *self = Slot::Free;
                        Take::Draw
                    }
                    WAIT_TIMEOUT => match Wait::register(object, timeout_ms, Box::new(wake)) {
                        Some(wait) => {
                            *self = Slot::Waiting { wait, timeouts, probes };
                            Take::Later
                        }
                        // No thread-pool wait: draw, and let `acquire` find what it finds.
                        None => {
                            *self = Slot::Free;
                            Take::Draw
                        }
                    },
                    // `WAIT_FAILED` or `WAIT_ABANDONED`: handle is no longer valid; let acquire
                    // inspect the surface rather than looping on a dead waitable object.
                    _ => {
                        *self = Slot::Free;
                        Take::Draw
                    }
                }
            }
        }
    }

    /// The registered wait came back. Signalled: the swap chain has room (its count is ours now).
    /// Timed out: the frame is still queued, so it stays owed until the next gate checks liveness
    /// and re-arms the wait, granting at most exponentially backed-off probe draws if the object
    /// never signals. Any unknown or failed wait outcome resets the slot to `Free` and returns
    /// `CameBack::Failed` for conservative non-quiet recovery. Stale wakes (while the active wait
    /// is still pending) are ignored.
    pub(crate) fn came_back(&mut self) -> CameBack {
        let Slot::Waiting { wait, timeouts, probes } = self else {
            return CameBack::Stale;
        };
        match wait.outcome() {
            WAIT_PENDING => CameBack::Stale,
            WAIT_SIGNALLED => {
                *self = Slot::Free;
                CameBack::Ready
            }
            WAIT_TIMED_OUT => {
                let next_timeouts = timeouts.saturating_add(1);
                let probes = *probes;
                if next_timeouts >= timeout_budget(probes) {
                    *self = Slot::Probing { probes: probes.saturating_add(1) };
                    CameBack::Probe
                } else {
                    *self = Slot::Owed { timeouts: next_timeouts, probes };
                    CameBack::TimedOut
                }
            }
            _ => {
                *self = Slot::Free;
                CameBack::Failed
            }
        }
    }

    /// A frame was presented. Preserves consecutive fallback-probe count when the frame was
    /// granted as a timeout probe; resets it after any confirmed draw.
    pub(crate) fn presented(&mut self) {
        let probes = match *self {
            Slot::Probing { probes } => probes,
            Slot::Free | Slot::Owed { .. } | Slot::Waiting { .. } => 0,
        };
        *self = Slot::Owed { timeouts: 0, probes };
    }

    /// The swap chain was configured in place (`ResizeBuffers`): on success it is the same swap
    /// chain and keeps its waitable semaphore and count, so any `Owed` or `Waiting` state stays;
    /// on failure wgpu dropped the swap chain, so any outstanding wait is cleared.
    pub(crate) fn reconfigured(&mut self, ok: bool) {
        if !ok {
            self.reset();
        }
    }

    /// The swap chain was replaced or dropped: nothing of ours is queued on it.
    pub(crate) fn reset(&mut self) {
        *self = Slot::Free;
    }
}

/// Shared state handed to the Win32 thread-pool wait callback (`came`).
#[cfg(target_os = "windows")]
pub(crate) struct WaitContext {
    wake: Box<dyn Fn() + Send>,
    outcome: AtomicU8,
}

#[cfg(target_os = "windows")]
impl WaitContext {
    fn new(wake: Box<dyn Fn() + Send>) -> Self {
        Self { wake, outcome: AtomicU8::new(WAIT_PENDING) }
    }
}

/// A one-shot thread-pool wait on a copy of the swap chain's object, so wgpu closing its handle
/// (a reconfigure makes a new one) never leaves the wait on a closed handle.
#[cfg(target_os = "windows")]
pub(crate) struct Wait {
    wait: HANDLE,
    object: HANDLE,
    context: *mut WaitContext,
}

#[cfg(target_os = "windows")]
impl Wait {
    fn outcome(&self) -> u8 {
        // SAFETY: `context` lives until `Drop` unregisters the wait and frees it.
        unsafe { &*self.context }.outcome.load(Ordering::Acquire)
    }

    fn register(object: HANDLE, timeout_ms: u32, wake: Box<dyn Fn() + Send>) -> Option<Wait> {
        let mut copy: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a live handle of this process into this process.
        let ok = unsafe { DuplicateHandle(GetCurrentProcess(), object, GetCurrentProcess(), &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok == 0 {
            return None;
        }
        let context = Box::into_raw(Box::new(WaitContext::new(wake)));
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: `context` lives until `drop` has unregistered the wait and its callback is done;
        // the callback only stores `outcome` and calls `wake`.
        let ok = unsafe {
            RegisterWaitForSingleObject(&mut wait, copy, Some(came), context.cast(), timeout_ms, WT_EXECUTEONLYONCE | WT_EXECUTEINWAITTHREAD)
        };
        if ok == 0 {
            // SAFETY: both are ours and unused.
            unsafe {
                drop(Box::from_raw(context));
                CloseHandle(copy);
            }
            return None;
        }
        Some(Wait { wait, object: copy, context })
    }
}

#[cfg(target_os = "windows")]
impl Drop for Wait {
    fn drop(&mut self) {
        // SAFETY: waits for a running callback to finish, so `context` is no longer in use.
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.context));
            CloseHandle(self.object);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn came(context: *mut c_void, timed_out: bool) {
    // SAFETY: the `Box<WaitContext>` `register` made, alive until the wait is unregistered.
    let context = unsafe { &*(context as *const WaitContext) };
    let outcome = if timed_out { WAIT_TIMED_OUT } else { WAIT_SIGNALLED };
    context.outcome.store(outcome, Ordering::Release);
    let _ = run_wake_guarded(context.wake.as_ref());
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;

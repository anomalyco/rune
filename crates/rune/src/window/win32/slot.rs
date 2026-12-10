//! Windows: when a window's or an overlay's swap chain can take its next frame. It holds at most
//! one frame the compositor hasn't shown (`FRAME_LATENCY`), and its waitable object is signalled
//! when it can take another. wgpu doesn't wait on it
//! (`Dx12UseFrameLatencyWaitableObject::DontWait`): a frame that blocked in `acquire` would be
//! built from the input that came before the wait, and the input that came during it would wait a
//! frame more. Instead a surface that wants a frame while the swap chain is full arms a reusable
//! Win32 thread-pool wait (`CreateThreadpoolWait` / `SetThreadpoolWait`) to wake the loop when it
//! isn't; the loop then handles every input that came meanwhile, and the frame is built from all of
//! it. Nothing waits, and no thread runs, while the surface draws nothing.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{
    CloseHandle, CompareObjectHandles, DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolWait, CreateThreadpoolWait, GetCurrentProcess, PTP_CALLBACK_INSTANCE, PTP_WAIT,
    SetThreadpoolWait, WaitForSingleObject, WaitForThreadpoolWaitCallbacks,
};

/// Persistent wake sink invoked on the Win32 thread-pool thread with the completed wait's
/// monotonic ticket.
#[cfg(target_os = "windows")]
pub(crate) type SlotWake = Arc<dyn Fn(u64) + Send + Sync>;

/// How long one armed thread-pool wait lasts before waking the loop to re-check GPU and swap-chain
/// liveness. A timeout alone does not grant a draw: a saturated GPU can hold a healthy swap chain
/// full for seconds or minutes, and drawing anyway would queue frames without bound.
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
#[cfg(target_os = "windows")]
const WAIT_FAILED_OUTCOME: u8 = 3;

#[cfg(target_os = "windows")]
const OUTCOME_MASK: u64 = 0b11;
#[cfg(target_os = "windows")]
const TICKET_SHIFT: u32 = 2;
/// Maximum monotonic ticket value that fits in the upper 62 bits of `TpContext::completed`.
#[cfg(target_os = "windows")]
const MAX_TICKET: u64 = (1u64 << 62) - 1;

#[cfg(target_os = "windows")]
#[inline]
const fn pack_result(ticket: u64, outcome: u8) -> u64 {
    (ticket << TICKET_SHIFT) | ((outcome as u64) & OUTCOME_MASK)
}

#[cfg(target_os = "windows")]
#[inline]
const fn unpack_result(packed: u64) -> (u64, u8) {
    (packed >> TICKET_SHIFT, (packed & OUTCOME_MASK) as u8)
}

/// Converts a millisecond timeout into a Win32 relative `FILETIME` for `SetThreadpoolWait`.
///
/// - `u32::MAX` (`INFINITE`) returns `None` (`NULL` pointer = wait indefinitely).
/// - `0` returns a zero `FILETIME` (immediate timeout if unsignalled).
/// - `1..u32::MAX` returns `-(ms * 10_000)` in 100 ns intervals.
#[cfg(target_os = "windows")]
#[inline]
pub(crate) const fn relative_filetime(timeout_ms: u32) -> Option<FILETIME> {
    if timeout_ms == u32::MAX {
        return None;
    }
    let rel_100ns = -((timeout_ms as i64) * 10_000);
    let bits = rel_100ns as u64;
    Some(FILETIME {
        dwLowDateTime: bits as u32,
        dwHighDateTime: (bits >> 32) as u32,
    })
}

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

/// Invokes `wake` inside `catch_unwind` so a Win32 thread-pool wait callback never unwinds across
/// `extern "system"`.
pub(crate) fn run_wake_guarded(wake: &(dyn Fn() + Send)) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(wake)) {
        Ok(()) => true,
        Err(_) => {
            eprintln!("rune: swap-chain slot wake callback panicked");
            false
        }
    }
}

/// Invokes a ticketed `wake` inside `catch_unwind` so `tp_wait_callback` never unwinds across
/// `extern "system"`.
#[cfg(target_os = "windows")]
pub(crate) fn run_wake_guarded_ticket(wake: &(dyn Fn(u64) + Send + Sync), ticket: u64) -> bool {
    run_wake_guarded(&|| wake(ticket))
}

/// Explicit state machine for one surface's swap-chain frame slot.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SlotState {
    /// No frame of ours is queued (none yet, swap chain was reset/replaced, or the last draw
    /// consumed its room).
    #[default]
    Free,
    /// Room on the swap chain was already claimed for the upcoming draw (either by
    /// `settle_window_frame` polling `WAIT_OBJECT_0` right after `presented()`, or by a
    /// signalled `WakeEvent::FrameSlot` wait completing). The next `take` consumes `Ready -> Free`
    /// and returns `Take::Draw` without calling `WaitForSingleObject` again.
    Ready,
    /// A single fallback probe draw was granted after `probes` consecutive timeout budgets expired
    /// with no semaphore signal. Preserves `probes` across `presented` so backoff doubles until a
    /// real signal arrives.
    Probing { probes: u32 },
    /// A frame was presented: the next one waits until the object says the queue has room.
    /// `timeouts` counts `WAIT_MS` waits that timed out for this queued frame; `probes` counts
    /// consecutive unconfirmed fallback draws before it without a semaphore signal.
    Owed { timeouts: u32, probes: u32 },
    /// Owed, and the reusable thread-pool wait is currently armed for `ticket`.
    Waiting { ticket: u64, timeouts: u32, probes: u32 },
}

/// One surface's swap chain, as the next frame sees it: an app window's or an overlay's.
///
/// Keeps one persistent duplicated waitable `HANDLE` and one reusable `PTP_WAIT` per live swap
/// chain so steady-state frames avoid per-frame `DuplicateHandle`, heap-allocated wait contexts,
/// and blocking `UnregisterWaitEx` calls.
#[cfg(target_os = "windows")]
pub(crate) struct Slot {
    state: SlotState,
    /// Strictly monotonic non-zero ticket counter (`1..=MAX_TICKET`), never reset by `reset()`.
    next_ticket: u64,
    /// Persistent wake sink configured once per window or overlay (zero per-frame allocation).
    wake: Option<SlotWake>,
    /// Reusable thread-pool wait bound to one duplicated swap-chain kernel object.
    tp: Option<ReusableTpWait>,
}

#[cfg(target_os = "windows")]
impl Default for Slot {
    fn default() -> Self {
        Self {
            state: SlotState::Free,
            next_ticket: 1,
            wake: None,
            tp: None,
        }
    }
}

/// What the surface's next frame does (`Slot::take` / `Slot::arm_after_present`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Take {
    /// Draw now.
    Draw,
    /// Don't: the armed thread-pool wait asks for the frame (`WakeEvent::FrameSlot`).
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
    /// Not waiting, ticket mismatch, or the current wait has not completed yet (a stale wake from
    /// an earlier wait): leave the active wait undisturbed.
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
#[inline]
fn next_ticket(counter: &mut u64) -> u64 {
    let ticket = *counter;
    *counter = if ticket >= MAX_TICKET { 1 } else { ticket + 1 };
    ticket
}

#[cfg(target_os = "windows")]
fn surface_waitable(surface: &wgpu::Surface) -> Option<HANDLE> {
    // SAFETY: the object is the live swap chain's; `Slot` waits on its own duplicated copy.
    unsafe {
        surface
            .as_hal::<wgpu::hal::api::Dx12>()
            .and_then(|h| h.waitable_handle())
            .map(|h| h.0)
    }
}

#[cfg(target_os = "windows")]
impl Slot {
    /// Creates a slot with a persistent wake sink reused across all wait cycles with zero
    /// per-frame heap allocation.
    pub(crate) fn with_wake(wake: SlotWake) -> Self {
        Self { wake: Some(wake), ..Self::default() }
    }

    /// Whether a thread-pool wait is currently armed for swap-chain room.
    pub(crate) fn waiting(&self) -> bool {
        matches!(self.state, SlotState::Waiting { .. })
    }

    fn alloc_ticket(&mut self) -> u64 {
        next_ticket(&mut self.next_ticket)
    }

    /// Takes room on `surface`'s swap chain inside `gate()`, consuming any pre-acquired `Ready`
    /// state without re-polling `WaitForSingleObject`, or polling/arming the DX12 waitable object.
    pub(crate) fn take_surface(&mut self, surface: &wgpu::Surface) -> Take {
        self.poll_or_arm(surface_waitable(surface), WAIT_MS, None, false)
    }

    /// Polls or arms `surface`'s DX12 waitable object immediately after `presented()` (inside
    /// `settle_window_frame`) before requesting another redraw.
    ///
    /// - If room is already open (`Take::Draw`), enters `SlotState::Ready` so the next `gate()`
    ///   consumes it cleanly without double-taking the semaphore.
    /// - If full (`Take::Later`), arms the reusable thread-pool wait so `WakeEvent::FrameSlot`
    ///   wakes the loop at VBlank, skipping the wasted pre-VBlank `RedrawRequested` turn.
    pub(crate) fn arm_after_present_surface(&mut self, surface: &wgpu::Surface) -> Take {
        self.poll_or_arm(surface_waitable(surface), WAIT_MS, None, true)
    }

    #[cfg(test)]
    pub(crate) fn arm_after_present(&mut self, waitable: Option<HANDLE>) -> Take {
        self.poll_or_arm(waitable, WAIT_MS, None, true)
    }

    #[cfg(test)]
    pub(crate) fn arm_after_present_with_timeout(
        &mut self,
        waitable: Option<HANDLE>,
        timeout_ms: u32,
    ) -> Take {
        self.poll_or_arm(waitable, timeout_ms, None, true)
    }

    #[cfg(test)]
    pub(crate) fn take_persistent(&mut self, waitable: Option<HANDLE>) -> Take {
        self.poll_or_arm(waitable, WAIT_MS, None, false)
    }

    #[cfg(test)]
    pub(crate) fn take_persistent_with_timeout(&mut self, waitable: Option<HANDLE>, timeout_ms: u32) -> Take {
        self.poll_or_arm(waitable, timeout_ms, None, false)
    }

    /// The frame about to draw takes the swap chain's room, or waits for it. `waitable` is the
    /// swap chain's object; `wake` asks the loop for the frame from the thread-pool thread.
    #[cfg(test)]
    pub(crate) fn take(&mut self, waitable: Option<HANDLE>, wake: impl Fn() + Send + 'static) -> Take {
        self.take_with_timeout(waitable, WAIT_MS, wake)
    }

    #[cfg(test)]
    pub(crate) fn take_with_timeout(
        &mut self,
        waitable: Option<HANDLE>,
        timeout_ms: u32,
        wake: impl Fn() + Send + 'static,
    ) -> Take {
        let wake = std::sync::Mutex::new(wake);
        let sink: SlotWake = Arc::new(move |_| {
            let guard = wake.lock().unwrap_or_else(|e| e.into_inner());
            guard();
        });
        self.poll_or_arm(waitable, timeout_ms, Some(sink), false)
    }

    fn poll_or_arm(
        &mut self,
        waitable: Option<HANDLE>,
        timeout_ms: u32,
        wake_override: Option<SlotWake>,
        preserve_ready: bool,
    ) -> Take {
        match self.state {
            SlotState::Free | SlotState::Probing { .. } => {
                if waitable.is_none() {
                    self.tp = None;
                }
                Take::Draw
            }
            SlotState::Ready => {
                if waitable.is_none() {
                    self.tp = None;
                }
                if !preserve_ready {
                    self.state = SlotState::Free;
                }
                Take::Draw
            }
            // A resize configures the same swap chain again (`ResizeBuffers`): its kernel
            // semaphore and count survive even though wgpu closes its old handle and fetches a new
            // one, so a wait armed on a duplicated handle still wakes, and a frame owed before the
            // configure still waits after it. Only a replaced or lost swap chain starts afresh
            // (`reset`, or `waitable` disappearing).
            SlotState::Waiting { .. } => {
                if waitable.is_some() {
                    Take::Later
                } else {
                    self.tp = None;
                    self.state = SlotState::Free;
                    Take::Draw
                }
            }
            SlotState::Owed { timeouts, probes } => {
                let Some(object) = waitable else {
                    self.tp = None;
                    self.state = SlotState::Free;
                    return Take::Draw;
                };
                if self.tp.as_ref().is_some_and(|tp| !tp.matches_object(object)) {
                    self.tp = None;
                }
                // SAFETY: the swap chain's live object; a zero timeout only polls it (and takes
                // its count when it's signalled).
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
                        self.state = if preserve_ready { SlotState::Ready } else { SlotState::Free };
                        Take::Draw
                    }
                    WAIT_TIMEOUT => {
                        let need_new_tp = match (&self.tp, &wake_override) {
                            (Some(tp), Some(w)) => !Arc::ptr_eq(&tp.context().wake, w),
                            (Some(tp), None) => {
                                self.wake.as_ref().is_none_or(|w| !Arc::ptr_eq(&tp.context().wake, w))
                            }
                            (None, _) => true,
                        };
                        let tp = if need_new_tp {
                            self.tp = None;
                            let Some(wake) = wake_override.or_else(|| self.wake.clone()) else {
                                self.state = SlotState::Free;
                                return Take::Draw;
                            };
                            let Some(tp) = ReusableTpWait::new(object, wake) else {
                                self.state = SlotState::Free;
                                return Take::Draw;
                            };
                            self.tp.insert(tp)
                        } else {
                            self.tp.as_mut().expect("ReusableTpWait exists when reused")
                        };
                        let ticket = next_ticket(&mut self.next_ticket);
                        tp.arm(ticket, timeout_ms);
                        self.state = SlotState::Waiting { ticket, timeouts, probes };
                        Take::Later
                    }
                    // `WAIT_FAILED` or `WAIT_ABANDONED`: handle is no longer valid; let acquire
                    // inspect the surface rather than looping on a dead waitable object.
                    _ => {
                        self.tp = None;
                        self.state = SlotState::Free;
                        Take::Draw
                    }
                }
            }
        }
    }

    /// The armed wait came back for `ticket`.
    ///
    /// - Stale ticket (wrong ticket, zero ticket, not waiting, or active wait has not written a
    ///   completion yet): O(1) no-op returning `CameBack::Stale`.
    /// - Signalled: enters `SlotState::Ready` (preserving the reusable `PTP_WAIT` for future
    ///   frames) and returns `CameBack::Ready`.
    /// - Timed out: keeps backpressure (`Owed`) until the next gate checks liveness and re-arms,
    ///   granting at most exponentially backed-off probe draws (`Probing`) if the object never
    ///   signals.
    /// - Failed/unknown: drops the reusable wait (`Free`) and returns `CameBack::Failed` for
    ///   conservative non-quiet recovery.
    pub(crate) fn came_back(&mut self, ticket: u64) -> CameBack {
        let SlotState::Waiting { ticket: active, timeouts, probes } = self.state else {
            return CameBack::Stale;
        };
        if ticket == 0 || ticket != active {
            return CameBack::Stale;
        }
        let Some(tp) = self.tp.as_ref() else {
            self.state = SlotState::Free;
            return CameBack::Failed;
        };
        let (done_ticket, outcome) = unpack_result(tp.context().completed.load(Ordering::Acquire));
        if done_ticket != active || outcome == WAIT_PENDING {
            return CameBack::Stale;
        }
        match outcome {
            WAIT_SIGNALLED => {
                self.state = SlotState::Ready;
                CameBack::Ready
            }
            WAIT_TIMED_OUT => {
                let next_timeouts = timeouts.saturating_add(1);
                if next_timeouts >= timeout_budget(probes) {
                    self.state = SlotState::Probing { probes: probes.saturating_add(1) };
                    CameBack::Probe
                } else {
                    self.state = SlotState::Owed { timeouts: next_timeouts, probes };
                    CameBack::TimedOut
                }
            }
            _ => {
                self.tp = None;
                self.state = SlotState::Free;
                CameBack::Failed
            }
        }
    }

    /// A frame was presented. Preserves consecutive fallback-probe count when the frame was
    /// granted as a timeout probe; resets it after any confirmed draw.
    pub(crate) fn presented(&mut self) {
        let probes = match self.state {
            SlotState::Probing { probes } => probes,
            SlotState::Waiting { .. } => {
                // Disarm any in-flight wait before a subsequent frame can reuse `self.tp`.
                if let Some(tp) = self.tp.as_mut() {
                    tp.disarm();
                }
                0
            }
            SlotState::Free | SlotState::Ready | SlotState::Owed { .. } => 0,
        };
        self.state = SlotState::Owed { timeouts: 0, probes };
    }

    /// The swap chain was configured in place (`ResizeBuffers`): on success it is the same swap
    /// chain and keeps its waitable semaphore and count, so any `Ready`, `Owed`, `Probing`, or
    /// `Waiting` state stays; on failure wgpu dropped the swap chain, so any outstanding wait and
    /// duplicated handle are cleared.
    pub(crate) fn reconfigured(&mut self, ok: bool) {
        if !ok {
            self.reset();
        }
    }

    /// The swap chain was replaced or dropped: disarms and releases the reusable thread-pool wait
    /// and duplicated handle, resets to `Free`, and advances the monotonic ticket so any queued
    /// `WakeEvent::FrameSlot` from before the reset is ignored.
    pub(crate) fn reset(&mut self) {
        self.tp = None;
        self.state = SlotState::Free;
        self.alloc_ticket();
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> SlotState {
        self.state
    }

    #[cfg(test)]
    pub(crate) fn active_ticket(&self) -> Option<u64> {
        match self.state {
            SlotState::Waiting { ticket, .. } => Some(ticket),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn tp_matches_handle(&self, handle: HANDLE) -> bool {
        self.tp.as_ref().is_some_and(|tp| tp.matches_object(handle))
    }

    #[cfg(test)]
    pub(crate) fn tp_wait_raw(&self) -> Option<PTP_WAIT> {
        self.tp.as_ref().map(|tp| tp.tp)
    }

    #[cfg(test)]
    pub(crate) fn inject_test_outcome(&self, outcome: u8) {
        let SlotState::Waiting { ticket, .. } = self.state else {
            panic!("expected SlotState::Waiting");
        };
        let tp = self.tp.as_ref().expect("expected ReusableTpWait while Waiting");
        tp.context()
            .completed
            .store(pack_result(ticket, outcome), Ordering::Release);
    }
}

/// Shared state handed to the Win32 thread-pool wait callback (`tp_wait_callback`).
#[cfg(target_os = "windows")]
pub(crate) struct TpContext {
    wake: SlotWake,
    /// Ticket armed for the active wait cycle (`0` when disarmed).
    armed_ticket: AtomicU64,
    /// Packed `(ticket, outcome)` written before `wake(ticket)` fires.
    completed: AtomicU64,
}

#[cfg(target_os = "windows")]
impl TpContext {
    pub(crate) fn new(wake: SlotWake) -> Self {
        Self {
            wake,
            armed_ticket: AtomicU64::new(0),
            completed: AtomicU64::new(0),
        }
    }
}

/// Persistent Win32 thread-pool wait (`CreateThreadpoolWait` / `SetThreadpoolWait`) paired with
/// one duplicated copy of the swap chain's waitable object, so steady-state frames re-arm the
/// same wait object without duplicating/closing handles or blocking in `UnregisterWaitEx`.
#[cfg(target_os = "windows")]
struct ReusableTpWait {
    tp: PTP_WAIT,
    dup: HANDLE,
    context: *mut TpContext,
}

#[cfg(target_os = "windows")]
impl ReusableTpWait {
    fn new(object: HANDLE, wake: SlotWake) -> Option<Self> {
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a live waitable handle of this process into this process so wgpu
        // closing its handle on `ResizeBuffers` never leaves an armed wait on a closed handle.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                object,
                GetCurrentProcess(),
                &mut dup,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return None;
        }
        let context = Box::into_raw(Box::new(TpContext::new(wake)));
        // SAFETY: `context` lives until `Drop` disarms `tp` and waits for all callbacks to finish.
        // Passing null for `pcbe` binds to the default process thread pool.
        let tp = unsafe {
            CreateThreadpoolWait(Some(tp_wait_callback), context.cast(), std::ptr::null())
        };
        if tp == 0 {
            // SAFETY: `CreateThreadpoolWait` failed, so both `context` and `dup` are exclusively
            // owned here with no callbacks referencing them.
            unsafe {
                drop(Box::from_raw(context));
                CloseHandle(dup);
            }
            return None;
        }
        Some(Self { tp, dup, context })
    }

    fn matches_object(&self, object: HANDLE) -> bool {
        // SAFETY: `self.dup` is a live duplicated handle owned by `self` and `object` is the
        // swap chain's live waitable handle. `CompareObjectHandles` (Windows 10+) returns
        // non-zero iff both handles refer to the same underlying kernel object.
        unsafe { CompareObjectHandles(self.dup, object) != 0 }
    }

    fn context(&self) -> &TpContext {
        // SAFETY: `self.context` is a live `Box<TpContext>` allocated in `new` and freed only in
        // `Drop` after `WaitForThreadpoolWaitCallbacks(self.tp, 1)` returns.
        unsafe { &*self.context }
    }

    fn arm(&mut self, ticket: u64, timeout_ms: u32) {
        self.context().armed_ticket.store(ticket, Ordering::Release);
        let timeout = relative_filetime(timeout_ms);
        let pft = timeout.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `self.tp` and `self.dup` are live handles owned by `self`; `pft` points to the
        // stack `FILETIME` for the duration of `SetThreadpoolWait` (which copies it before
        // returning) or is null for an infinite wait.
        unsafe {
            SetThreadpoolWait(self.tp, self.dup, pft);
        }
    }

    fn disarm(&mut self) {
        self.context().armed_ticket.store(0, Ordering::Release);
        // SAFETY: `self.tp` is live; passing a null handle and null timeout stops new callbacks
        // from being queued, and `WaitForThreadpoolWaitCallbacks(..., 1)` cancels pending ones and
        // blocks until any running callback returns.
        unsafe {
            SetThreadpoolWait(self.tp, std::ptr::null_mut(), std::ptr::null());
            WaitForThreadpoolWaitCallbacks(self.tp, 1);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for ReusableTpWait {
    fn drop(&mut self) {
        self.disarm();
        // SAFETY: `disarm()` has cancelled pending callbacks and waited for every running callback
        // to return, so `self.tp`, `self.context`, and `self.dup` have no concurrent users.
        unsafe {
            CloseThreadpoolWait(self.tp);
            drop(Box::from_raw(self.context));
            CloseHandle(self.dup);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn tp_wait_callback(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _wait: PTP_WAIT,
    wait_result: u32,
) {
    // SAFETY: `context` is the `Box<TpContext>` allocated by `ReusableTpWait::new`, guaranteed to
    // outlive every callback invocation because `Drop` waits for all callbacks to finish first.
    let ctx = unsafe { &*(context.cast::<TpContext>()) };
    let ticket = ctx.armed_ticket.load(Ordering::Acquire);
    if ticket == 0 {
        return;
    }
    let outcome = match wait_result {
        WAIT_OBJECT_0 => WAIT_SIGNALLED,
        WAIT_TIMEOUT => WAIT_TIMED_OUT,
        _ => WAIT_FAILED_OUTCOME,
    };
    ctx.completed.store(pack_result(ticket, outcome), Ordering::Release);
    let _ = run_wake_guarded_ticket(ctx.wake.as_ref(), ticket);
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "slot_tp_tests.rs"]
mod tp_tests;

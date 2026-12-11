//! Windows: when a window's or an overlay's swap chain can take its next frame. It holds at most
//! `desired_maximum_frame_latency` frames (`FRAME_LATENCY = 2` by default, or `1` with explicit
//! `.frame_latency(1)`) that the compositor hasn't shown, and its waitable semaphore releases one
//! permit each time a frame finishes presenting. wgpu doesn't wait on it
//! (`Dx12UseFrameLatencyWaitableObject::DontWait`): a frame that blocked in `acquire` would be
//! built from the input that came before the wait, and the input that came during it would wait a
//! frame more. Instead a surface that wants a frame while the swap chain is full arms a reusable
//! Win32 thread-pool wait (`CreateThreadpoolWait` / `SetThreadpoolWait`) to wake the loop when it
//! isn't; the loop then handles every input that came meanwhile, and the frame is built from all of
//! it. Nothing waits, and no thread runs, while the surface draws nothing.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;

#[cfg(target_os = "windows")]
use crate::time::Instant;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::HANDLE;
#[cfg(all(test, target_os = "windows"))]
use windows_sys::Win32::System::Threading::PTP_WAIT;

#[cfg(target_os = "windows")]
mod tp_wait;

#[cfg(target_os = "windows")]
use tp_wait::{
    BoundHandle, DirectDebit, MAX_TICKET, PollOnce, RepayResult, ReusableTpWait, WAIT_PENDING,
    WAIT_SIGNALLED, WAIT_TIMED_OUT, consume_or_mark_unpaid, poll_once, repay_surplus,
    unpack_result,
};
#[cfg(all(test, target_os = "windows"))]
use tp_wait::{
    TpContext, WAIT_FAILED_OUTCOME, pack_result, relative_filetime, tp_wait_callback,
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

/// Whether an `Owed` slot is freshly presented, continuing a stall wait, or waiting for one
/// permit right after repaying all probe debt (`surplus -> 0`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OwedWait {
    /// Freshly presented; no wait has started yet.
    #[default]
    Fresh,
    /// Continuing a stall wait that first entered `SlotState::Waiting` at `started`.
    Continuing { timeouts: u32, started: Instant },
    /// All prior probe debt (`surplus`) was just repaid to `0`, leaving `0` permits in the
    /// semaphore. Wait up to `AFTER_DEBT_RECOVERY_TIMEOUTS` for any slower frame's release; if none
    /// arrives, request same-device swap-chain recreation rather than granting an uncharged permit.
    AfterDebtPaid { timeouts: u32, started: Instant },
}

#[cfg(target_os = "windows")]
impl OwedWait {
    #[inline]
    fn reset_timeouts(self) -> Self {
        match self {
            Self::Fresh => Self::Fresh,
            Self::Continuing { started, .. } | Self::AfterDebtPaid { started, .. } => {
                Self::Continuing { timeouts: 0, started }
            }
        }
    }

    #[inline]
    fn elapsed_us(self, now: Instant) -> Option<u64> {
        match self {
            Self::Fresh => None,
            Self::Continuing { started, .. } | Self::AfterDebtPaid { started, .. } => {
                Some(elapsed_us(started, now))
            }
        }
    }

    #[inline]
    fn started_or_now(self) -> Instant {
        match self {
            Self::Fresh => crate::time::now(),
            Self::Continuing { started, .. } | Self::AfterDebtPaid { started, .. } => started,
        }
    }

    #[inline]
    fn timeouts_and_started(self) -> (u32, Instant) {
        match self {
            Self::Fresh => (0, crate::time::now()),
            Self::Continuing { timeouts, started } | Self::AfterDebtPaid { timeouts, started } => {
                (timeouts, started)
            }
        }
    }
}

/// Mode of an armed `SlotState::Waiting` cycle.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitKind {
    /// Ordinary backpressure wait toward `timeout_budget(probes)`.
    Normal { timeouts: u32, probes: u32, surplus: u32 },
    /// Post-debt-repayment wait (`surplus == 0`): a signal draws normally, whereas
    /// `AFTER_DEBT_RECOVERY_TIMEOUTS` consecutive timeouts request swap-chain recreation.
    AfterDebtPaid { timeouts: u32 },
}

/// Explicit state machine for one surface's swap-chain frame slot.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SlotState {
    /// No frame of ours has claimed a permit yet on this swap chain (none yet, or swap chain was
    /// reset/replaced). The next `take_surface` claims one non-blocking permit when signalled
    /// (`Free -> Claimed`) so a fresh swap chain's initial `M` permits balance `M -> M - 1`
    /// without ever blocking an initial draw.
    #[default]
    Free,
    /// Room on the swap chain was already claimed for the upcoming draw with zero unpaid debt
    /// (by `settle_window_frame` polling `WAIT_OBJECT_0` right after `presented_surface()`, or by
    /// a signalled `WakeEvent::FrameSlot` wait completing). The next `take` consumes
    /// `Ready -> Claimed` and returns `Take::Draw` without calling `WaitForSingleObject` again.
    Ready,
    /// The current draw in `gate()` already consumed its permit (`Free -> Claimed`,
    /// `Ready -> Claimed`, or `Owed -> Claimed`) with zero unpaid debt. Preserved if the frame
    /// skips presenting (e.g. unchanged `QuietTimer`) so the next `gate()` never double-takes the
    /// semaphore; transitions to `Owed` once the frame presents.
    Claimed,
    /// A single fallback probe draw was granted after `probes` consecutive timeout budgets expired
    /// with no semaphore signal. Preserves `probes` and increments `surplus` across `presented` so
    /// backoff doubles and late DXGI completion releases are repaid before granting a new draw.
    Probing { probes: u32, surplus: u32 },
    /// A frame was presented: the next draw must first repay `surplus` unpaid-present releases
    /// (if any) and then take one permit for itself from the waitable semaphore.
    Owed { wait: OwedWait, probes: u32, surplus: u32 },
    /// `Owed`, and the reusable thread-pool wait is currently armed for `ticket`, having first
    /// entered `Waiting` at `started`.
    Waiting { ticket: u64, kind: WaitKind, started: Instant },
}

/// One surface's swap chain, as the next frame sees it: an app window's or an overlay's.
///
/// Keeps one persistent duplicated kernel-object identity handle and one reusable `PTP_WAIT` per
/// live swap chain so steady-state frames avoid per-frame `DuplicateHandle`, heap-allocated wait
/// contexts, and blocking `UnregisterWaitEx` calls, while automatically resetting stale claims and
/// debt if the underlying swap chain is replaced.
#[cfg(target_os = "windows")]
pub(crate) struct Slot {
    state: SlotState,
    /// Strictly monotonic non-zero ticket counter (`1..=MAX_TICKET`), never reset by `reset()`.
    next_ticket: u64,
    /// Persistent wake sink configured once per window or overlay (zero per-frame allocation).
    wake: Option<SlotWake>,
    /// Kernel-object identity bound to all non-`Free` states via `CompareObjectHandles`.
    bound: Option<BoundHandle>,
    /// Reusable thread-pool wait bound to one duplicated swap-chain kernel object.
    tp: Option<ReusableTpWait>,
    /// Elapsed microseconds of the most recent completed DXGI wait (preserving original `started`
    /// across `WAIT_MS` timeout re-arms and `surplus` debt repayment).
    last_wait_us: Option<u64>,
}

#[cfg(target_os = "windows")]
impl Default for Slot {
    fn default() -> Self {
        Self {
            state: SlotState::Free,
            next_ticket: 1,
            wake: None,
            bound: None,
            tp: None,
            last_wait_us: None,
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
    /// The waitable object signalled and all prior unpaid debt is repaid: draw now.
    Ready,
    /// The waitable object signalled and repaid one or more units of unpaid probe debt
    /// (`surplus`), but no permit remained for a new draw yet: re-check liveness and re-arm
    /// without drawing or draining input.
    DebtPaid,
    /// The wait timed out without a signal: keep backpressure (`Owed`) and re-check GPU and
    /// swap-chain liveness on the gate before re-arming the wait.
    TimedOut,
    /// Consecutive timeouts reached `timeout_budget(probes)` with no signal: allow one fallback
    /// probe draw so a swap chain whose signal was lost can still recover.
    Probe,
    /// Post-debt-repayment waits timed out repeatedly with no older signal: recreate the swap chain
    /// on the same device to get a fresh semaphore rather than granting an uncharged permit.
    RecreateSurface,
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
    /// `Probe`, and `Failed` draw; `DebtPaid` and `TimedOut` re-check liveness and re-arm).
    #[inline]
    pub(crate) const fn should_redraw(self) -> bool {
        !matches!(self, Self::Stale)
    }

    /// Whether DXGI genuinely signalled the waitable semaphore (`Ready` or `DebtPaid`), proving
    /// authoritative compositor pacing is active.
    #[inline]
    pub(crate) const fn is_compositor_signal(self) -> bool {
        matches!(self, Self::Ready | Self::DebtPaid)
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
    /// Genuine swap-chain signals (`Ready`, `DebtPaid`) and ignored stale wakes (`Stale`) preserve
    /// quiet eligibility; timeout, fallback probe, and failed/unknown wait recovery keep
    /// conservative non-quiet redraws.
    #[inline]
    pub(crate) const fn preserves_quiet_timer(self) -> bool {
        matches!(self, Self::Ready | Self::DebtPaid | Self::Stale)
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
#[inline]
fn elapsed_us(started: Instant, now: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(started).as_micros()).unwrap_or(u64::MAX)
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

    /// Elapsed microseconds spent waiting for the most recently signalled DXGI swap-chain slot
    /// (spanning any `WAIT_MS` timeout re-arms or debt repayment), or `None` if unblocked.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn last_wait_us(&self) -> Option<u64> {
        self.last_wait_us
    }

    /// Takes and clears the elapsed microseconds of the most recently completed DXGI wait.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn take_last_wait_us(&mut self) -> Option<u64> {
        self.last_wait_us.take()
    }

    fn alloc_ticket(&mut self) -> u64 {
        next_ticket(&mut self.next_ticket)
    }

    fn clear_to_free(&mut self) {
        if matches!(self.state, SlotState::Waiting { .. }) {
            self.alloc_ticket();
        }
        self.tp = None;
        self.bound = None;
        self.state = SlotState::Free;
        self.last_wait_us = None;
    }

    /// Ensures `self.bound` holds a duplicated handle to `object`. Returns `false` when
    /// `DuplicateHandle` fails so callers never consume a permit or record unbound claims/debt.
    fn ensure_bound(&mut self, object: HANDLE) -> bool {
        if self.bound.as_ref().is_some_and(|b| b.matches_object(object)) {
            return true;
        }
        match BoundHandle::duplicate_from(object) {
            Some(bound) => {
                self.bound = Some(bound);
                true
            }
            None => false,
        }
    }

    fn arm_waiting(
        &mut self,
        object: HANDLE,
        timeout_ms: u32,
        wake_override: Option<SlotWake>,
        kind: WaitKind,
        started: Instant,
    ) -> Take {
        if self.tp.as_ref().is_some_and(|tp| !tp.matches_object(object)) {
            self.tp = None;
        }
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
                self.clear_to_free();
                return Take::Draw;
            };
            let Some(tp) = ReusableTpWait::new(object, wake) else {
                self.clear_to_free();
                return Take::Draw;
            };
            self.tp.insert(tp)
        } else {
            self.tp.as_mut().expect("ReusableTpWait exists when reused")
        };
        let ticket = next_ticket(&mut self.next_ticket);
        tp.arm(ticket, timeout_ms);
        self.last_wait_us = None;
        self.state = SlotState::Waiting { ticket, kind, started };
        Take::Later
    }

    /// Takes room on `surface`'s swap chain inside `gate()`, consuming any pre-acquired `Ready`
    /// state without re-polling `WaitForSingleObject`, or polling/arming the DX12 waitable object.
    pub(crate) fn take_surface(&mut self, surface: &wgpu::Surface) -> Take {
        self.poll_or_arm(surface_waitable(surface), WAIT_MS, None, false)
    }

    /// Polls or arms `surface`'s DX12 waitable object immediately after `presented_surface()`
    /// (inside `settle_window_frame`) before requesting another redraw.
    pub(crate) fn arm_after_present_surface(&mut self, surface: &wgpu::Surface) -> Take {
        self.poll_or_arm(surface_waitable(surface), WAIT_MS, None, true)
    }

    #[cfg(test)]
    pub(crate) fn arm_after_present(&mut self, waitable: Option<HANDLE>) -> Take { self.poll_or_arm(waitable, WAIT_MS, None, true) }
    #[cfg(test)]
    pub(crate) fn arm_after_present_with_timeout(&mut self, waitable: Option<HANDLE>, timeout_ms: u32) -> Take { self.poll_or_arm(waitable, timeout_ms, None, true) }
    #[cfg(test)]
    pub(crate) fn take_persistent(&mut self, waitable: Option<HANDLE>) -> Take { self.poll_or_arm(waitable, WAIT_MS, None, false) }
    #[cfg(test)]
    pub(crate) fn take_persistent_with_timeout(&mut self, waitable: Option<HANDLE>, timeout_ms: u32) -> Take { self.poll_or_arm(waitable, timeout_ms, None, false) }
    #[cfg(test)]
    pub(crate) fn take(&mut self, waitable: Option<HANDLE>, wake: impl Fn() + Send + 'static) -> Take { self.take_with_timeout(waitable, WAIT_MS, wake) }
    #[cfg(test)]
    pub(crate) fn take_with_timeout(&mut self, waitable: Option<HANDLE>, timeout_ms: u32, wake: impl Fn() + Send + 'static) -> Take {
        let wake = std::sync::Mutex::new(wake);
        let sink: SlotWake = Arc::new(move |_| { (wake.lock().unwrap_or_else(|e| e.into_inner()))(); });
        self.poll_or_arm(waitable, timeout_ms, Some(sink), false)
    }

    fn poll_or_arm(
        &mut self,
        waitable: Option<HANDLE>,
        timeout_ms: u32,
        wake_override: Option<SlotWake>,
        preserve_ready: bool,
    ) -> Take {
        let Some(object) = waitable else {
            self.clear_to_free();
            return Take::Draw;
        };
        // Claims, waits, probes, and unpaid debt belong strictly to one kernel semaphore object
        // (`CompareObjectHandles`). In-place `ResizeBuffers` duplicates match; a replaced kernel
        // object drops stale claims/debt cleanly before proceeding on the new swap chain.
        if self.bound.as_ref().is_some_and(|b| !b.matches_object(object)) {
            let was_owed_take = !preserve_ready && matches!(self.state, SlotState::Owed { .. });
            self.clear_to_free();
            if was_owed_take {
                self.state = SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 };
            }
        }
        match self.state {
            SlotState::Free => {
                if !preserve_ready {
                    self.last_wait_us = None;
                    if !self.ensure_bound(object) {
                        self.clear_to_free();
                        return Take::Draw;
                    }
                    match poll_once(object) {
                        PollOnce::Signalled => self.state = SlotState::Claimed,
                        PollOnce::TimedOut => self.bound = None,
                        PollOnce::Failed => self.clear_to_free(),
                    }
                }
                Take::Draw
            }
            SlotState::Ready => {
                if !preserve_ready {
                    self.state = SlotState::Claimed;
                }
                Take::Draw
            }
            SlotState::Claimed | SlotState::Probing { .. } => Take::Draw,
            SlotState::Waiting { .. } => {
                if self.tp.as_ref().is_some_and(|tp| tp.matches_object(object)) {
                    Take::Later
                } else {
                    self.clear_to_free();
                    Take::Draw
                }
            }
            SlotState::Owed { wait, probes, surplus } => {
                if !self.ensure_bound(object) {
                    self.clear_to_free();
                    return Take::Draw;
                }
                // Repay all unpaid probe/direct-present debt (`surplus`) BEFORE claiming a permit
                // for the next draw so late releases never authorize an over-budget draw.
                let (effective_wait, effective_probes, debt_just_cleared) =
                    match repay_surplus(object, surplus) {
                        RepayResult::Failed => {
                            self.clear_to_free();
                            return Take::Draw;
                        }
                        RepayResult::Pending { remaining, repaid_any } => {
                            let (w, p) = if repaid_any { (wait.reset_timeouts(), 0) } else { (wait, probes) };
                            let (timeouts, started) = w.timeouts_and_started();
                            return self.arm_waiting(object, timeout_ms, wake_override, WaitKind::Normal { timeouts, probes: p, surplus: remaining }, started);
                        }
                        RepayResult::Cleared { repaid_any } => {
                            if repaid_any {
                                (wait.reset_timeouts(), 0, true)
                            } else {
                                (wait, probes, false)
                            }
                        }
                    };
                match poll_once(object) {
                    PollOnce::Signalled => {
                        self.last_wait_us = effective_wait.elapsed_us(crate::time::now());
                        self.state =
                            if preserve_ready { SlotState::Ready } else { SlotState::Claimed };
                        Take::Draw
                    }
                    PollOnce::TimedOut => {
                        let (kind, started) = if debt_just_cleared {
                            (WaitKind::AfterDebtPaid { timeouts: 0 }, effective_wait.started_or_now())
                        } else if let OwedWait::AfterDebtPaid { timeouts, started } = effective_wait {
                            (WaitKind::AfterDebtPaid { timeouts }, started)
                        } else {
                            let (timeouts, started) = effective_wait.timeouts_and_started();
                            (WaitKind::Normal { timeouts, probes: effective_probes, surplus: 0 }, started)
                        };
                        self.arm_waiting(object, timeout_ms, wake_override, kind, started)
                    }
                    PollOnce::Failed => {
                        self.clear_to_free();
                        Take::Draw
                    }
                }
            }
        }
    }

    /// The armed wait came back for `ticket`.
    pub(crate) fn came_back(&mut self, ticket: u64) -> CameBack {
        let SlotState::Waiting { ticket: active, kind, started } = self.state else {
            return CameBack::Stale;
        };
        if ticket == 0 || ticket != active {
            return CameBack::Stale;
        }
        let Some(tp) = self.tp.as_ref() else {
            self.clear_to_free();
            return CameBack::Failed;
        };
        let (done_ticket, outcome) = unpack_result(tp.context().completed.load(Ordering::Acquire));
        if done_ticket != active || outcome == WAIT_PENDING {
            return CameBack::Stale;
        }
        match outcome {
            WAIT_SIGNALLED => match kind {
                WaitKind::AfterDebtPaid { .. } | WaitKind::Normal { surplus: 0, .. } => {
                    self.last_wait_us = Some(elapsed_us(started, crate::time::now()));
                    self.state = SlotState::Ready;
                    CameBack::Ready
                }
                WaitKind::Normal { surplus, .. } => {
                    // The signalled threadpool wait already consumed one permit: apply it to
                    // `surplus` first, repay any extra available debt, and only authorize `Ready`
                    // if debt reaches 0 AND one more permit is available for the new draw.
                    let remaining = match repay_surplus(tp.dup, surplus - 1) {
                        RepayResult::Cleared { .. } => 0,
                        RepayResult::Pending { remaining, .. } => remaining,
                        RepayResult::Failed => {
                            self.clear_to_free();
                            return CameBack::Failed;
                        }
                    };
                    if remaining == 0 {
                        match poll_once(tp.dup) {
                            PollOnce::Signalled => {
                                self.last_wait_us = Some(elapsed_us(started, crate::time::now()));
                                self.state = SlotState::Ready;
                                return CameBack::Ready;
                            }
                            PollOnce::TimedOut => {}
                            PollOnce::Failed => {
                                self.clear_to_free();
                                return CameBack::Failed;
                            }
                        }
                    }
                    let wait = if remaining == 0 {
                        OwedWait::AfterDebtPaid { timeouts: 0, started }
                    } else {
                        OwedWait::Continuing { timeouts: 0, started }
                    };
                    self.state = SlotState::Owed { wait, probes: 0, surplus: remaining };
                    CameBack::DebtPaid
                }
            },
            WAIT_TIMED_OUT => match kind {
                WaitKind::AfterDebtPaid { timeouts } => {
                    const AFTER_DEBT_RECOVERY_TIMEOUTS: u32 = 5;
                    let next = timeouts.saturating_add(1);
                    if next >= AFTER_DEBT_RECOVERY_TIMEOUTS {
                        // Probe retired and 500 ms passed with no older signal: ask the host to
                        // recreate the swap chain with a fresh semaphore (never mint an uncharged permit).
                        self.last_wait_us = Some(elapsed_us(started, crate::time::now()));
                        self.state = SlotState::Owed {
                            wait: OwedWait::Continuing { timeouts: 0, started },
                            probes: 0,
                            surplus: 0,
                        };
                        CameBack::RecreateSurface
                    } else {
                        self.state = SlotState::Owed {
                            wait: OwedWait::AfterDebtPaid { timeouts: next, started },
                            probes: 0,
                            surplus: 0,
                        };
                        CameBack::TimedOut
                    }
                }
                WaitKind::Normal { timeouts, probes, surplus } => {
                    let next_timeouts = timeouts.saturating_add(1);
                    if next_timeouts >= timeout_budget(probes) {
                        self.state =
                            SlotState::Probing { probes: probes.saturating_add(1), surplus };
                        CameBack::Probe
                    } else {
                        self.state = SlotState::Owed {
                            wait: OwedWait::Continuing { timeouts: next_timeouts, started },
                            probes,
                            surplus,
                        };
                        CameBack::TimedOut
                    }
                }
            },
            _ => {
                self.clear_to_free();
                CameBack::Failed
            }
        }
    }

    /// A frame was presented on `surface`. Preserves consecutive fallback-probe count when granted
    /// as a timeout probe; balances direct presents (hidden launcher or handover frames that
    /// bypassed `take_surface`) against `surface`'s waitable semaphore without draining `M > 1`.
    pub(crate) fn presented_surface(&mut self, surface: Option<&wgpu::Surface<'_>>) {
        self.presented_waitable(surface.and_then(surface_waitable));
    }

    #[cfg(test)]
    pub(crate) fn presented(&mut self) {
        if matches!(self.state, SlotState::Free) {
            self.state = SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 };
            return;
        }
        self.presented_waitable(None);
    }

    #[cfg(test)]
    pub(crate) fn presented_handle(&mut self, waitable: Option<HANDLE>) {
        self.presented_waitable(waitable);
    }

    fn apply_direct_debit(&mut self, waitable: Option<HANDLE>, base_surplus: u32) -> Option<u32> {
        let Some(object) = waitable else {
            return Some(base_surplus);
        };
        if !self.ensure_bound(object) {
            self.clear_to_free();
            return None;
        }
        match consume_or_mark_unpaid(Some(object)) {
            DirectDebit::Paid => Some(base_surplus),
            DirectDebit::Unpaid => Some(base_surplus.saturating_add(1)),
            DirectDebit::Failed => {
                self.clear_to_free();
                None
            }
        }
    }

    fn presented_waitable(&mut self, waitable: Option<HANDLE>) {
        if let Some(object) = waitable
            && self.bound.as_ref().is_some_and(|b| !b.matches_object(object))
        {
            self.clear_to_free();
        }
        let (probes, surplus) = match self.state {
            SlotState::Claimed | SlotState::Ready => {
                if let Some(object) = waitable && !self.ensure_bound(object) {
                    self.clear_to_free();
                    return;
                }
                (0, 0)
            }
            SlotState::Probing { probes, surplus } => {
                if let Some(object) = waitable && !self.ensure_bound(object) {
                    self.clear_to_free();
                    return;
                }
                (probes, surplus.saturating_add(1))
            }
            SlotState::Free => {
                if waitable.is_none() {
                    return;
                }
                let Some(surplus) = self.apply_direct_debit(waitable, 0) else { return; };
                (0, surplus)
            }
            SlotState::Owed { surplus, .. } => {
                let Some(surplus) = self.apply_direct_debit(waitable, surplus) else { return; };
                (0, surplus)
            }
            SlotState::Waiting { ticket, kind, .. } => {
                // Disarm without cancelling already-triggered callbacks (`cancel_pending = 0`) so
                // any `WAIT_OBJECT_0` semaphore consumption reconciles cleanly before we debit.
                let already_signalled = self.tp.as_mut().is_some_and(|tp| tp.disarm(ticket));
                self.alloc_ticket();
                let base_surplus = match kind {
                    WaitKind::Normal { surplus, .. } => surplus,
                    WaitKind::AfterDebtPaid { .. } => 0,
                };
                if already_signalled {
                    if let Some(object) = waitable && !self.ensure_bound(object) {
                        self.clear_to_free();
                        return;
                    }
                    (0, base_surplus)
                } else {
                    let Some(surplus) = self.apply_direct_debit(waitable, base_surplus) else {
                        return;
                    };
                    (0, surplus)
                }
            }
        };
        self.state = SlotState::Owed { wait: OwedWait::Fresh, probes, surplus };
    }

    /// The swap chain was configured in place (`ResizeBuffers`): on success it is the same swap
    /// chain and keeps its waitable semaphore and count, so any active state stays; on failure
    /// wgpu dropped the swap chain, so any outstanding wait and duplicated handle are cleared.
    pub(crate) fn reconfigured(&mut self, ok: bool) {
        if !ok {
            self.reset();
        }
    }

    /// The swap chain was replaced or dropped: disarms and releases the reusable thread-pool wait
    /// and duplicated handles, resets to `Free`, clears any recorded wait duration, and advances
    /// the monotonic ticket so any queued `WakeEvent::FrameSlot` from before the reset is ignored.
    pub(crate) fn reset(&mut self) {
        self.tp = None;
        self.bound = None;
        self.state = SlotState::Free;
        self.last_wait_us = None;
        self.alloc_ticket();
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> SlotState { self.state }
    #[cfg(test)]
    pub(crate) fn active_ticket(&self) -> Option<u64> {
        match self.state { SlotState::Waiting { ticket, .. } => Some(ticket), _ => None }
    }
    #[cfg(test)]
    pub(crate) fn tp_matches_handle(&self, handle: HANDLE) -> bool {
        self.tp.as_ref().is_some_and(|tp| tp.matches_object(handle))
    }
    #[cfg(test)]
    pub(crate) fn tp_wait_raw(&self) -> Option<PTP_WAIT> { self.tp.as_ref().map(|tp| tp.tp) }
    #[cfg(test)]
    pub(crate) fn inject_test_outcome(&self, outcome: u8) {
        let SlotState::Waiting { ticket, .. } = self.state else { panic!("expected SlotState::Waiting"); };
        let tp = self.tp.as_ref().expect("expected ReusableTpWait while Waiting");
        tp.context().completed.store(pack_result(ticket, outcome), Ordering::Release);
    }
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "slot_tp_tests.rs"]
mod tp_tests;

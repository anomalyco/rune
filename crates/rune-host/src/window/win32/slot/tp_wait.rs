//! Win32 waitable-handle FFI helpers, kernel-object identity handle (`BoundHandle`), and reusable
//! thread-pool wait (`CreateThreadpoolWait` / `SetThreadpoolWait`) for one DXGI swap chain.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_win32::Win32::Foundation::{
    CloseHandle, CompareObjectHandles, DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use rune_win32::Win32::System::Threading::{
    CloseThreadpoolWait, CreateThreadpoolWait, GetCurrentProcess, PTP_CALLBACK_INSTANCE, PTP_WAIT,
    SetThreadpoolWait, WaitForSingleObject, WaitForThreadpoolWaitCallbacks,
};

use super::{SlotWake, run_wake_guarded_ticket};

#[doc(hidden)] pub const WAIT_PENDING: u8 = 0;
#[doc(hidden)] pub const WAIT_SIGNALLED: u8 = 1;
#[doc(hidden)] pub const WAIT_TIMED_OUT: u8 = 2;
#[doc(hidden)] pub const WAIT_FAILED_OUTCOME: u8 = 3;

/// Upper bound on non-blocking debt-repayment polls executed in a single UI turn, so a
/// manual-reset event or large `surplus` never stalls one frame turn (remaining debt carries over).
const MAX_DRAIN: u32 = 64;

const OUTCOME_MASK: u64 = 0b11;
const TICKET_SHIFT: u32 = 2;
/// Maximum monotonic ticket value that fits in the upper 62 bits of `TpContext::completed`.
#[doc(hidden)] pub const MAX_TICKET: u64 = (1u64 << 62) - 1;
/// Bit 63 of `TpContext::armed_ticket`: set by `ReusableTpWait::disarm` so any already-triggered
/// `WAIT_OBJECT_0` callback still publishes `(ticket, WAIT_SIGNALLED)` into `completed` without
/// posting a stale wake to the event loop.
const SUPPRESS_WAKE_BIT: u64 = 1u64 << 63;

#[inline]
#[doc(hidden)] pub const fn pack_result(ticket: u64, outcome: u8) -> u64 {
    (ticket << TICKET_SHIFT) | ((outcome as u64) & OUTCOME_MASK)
}

#[inline]
#[doc(hidden)] pub const fn unpack_result(packed: u64) -> (u64, u8) {
    (packed >> TICKET_SHIFT, (packed & OUTCOME_MASK) as u8)
}

/// Converts a millisecond timeout into a Win32 relative `FILETIME` for `SetThreadpoolWait`.
///
/// - `u32::MAX` (`INFINITE`) returns `None` (`NULL` pointer = wait indefinitely).
/// - `0` returns a zero `FILETIME` (immediate timeout if unsignalled).
/// - `1..u32::MAX` returns `-(ms * 10_000)` in 100 ns intervals.
#[inline]
#[doc(hidden)] pub const fn relative_filetime(timeout_ms: u32) -> Option<FILETIME> {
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

/// Result of one non-blocking `WaitForSingleObject(object, 0)` poll.
#[doc(hidden)] pub enum PollOnce {
    Signalled,
    TimedOut,
    Failed,
}

#[doc(hidden)] pub fn poll_once(object: HANDLE) -> PollOnce {
    // SAFETY: `object` is a live Win32 waitable handle; zero timeout polls without blocking.
    match unsafe { WaitForSingleObject(object, 0) } {
        WAIT_OBJECT_0 => PollOnce::Signalled,
        WAIT_TIMEOUT => PollOnce::TimedOut,
        _ => PollOnce::Failed,
    }
}

/// Outcome of non-blockingly repaying unpaid `surplus` counts before claiming a new draw permit.
#[doc(hidden)] pub enum RepayResult {
    Cleared { repaid_any: bool },
    Pending { remaining: u32, repaid_any: bool },
    Failed,
}

#[doc(hidden)] pub fn repay_surplus(object: HANDLE, surplus: u32) -> RepayResult {
    let mut remaining = surplus;
    let mut repaid_any = false;
    let limit = surplus.min(MAX_DRAIN);
    for _ in 0..limit {
        match poll_once(object) {
            PollOnce::Signalled => {
                remaining -= 1;
                repaid_any = true;
            }
            PollOnce::TimedOut => {
                return RepayResult::Pending {
                    remaining,
                    repaid_any,
                };
            }
            PollOnce::Failed => return RepayResult::Failed,
        }
    }
    if remaining == 0 {
        RepayResult::Cleared { repaid_any }
    } else {
        RepayResult::Pending {
            remaining,
            repaid_any,
        }
    }
}

/// Outcome of attempting to debit one permit for a direct present that bypassed `take_surface`.
#[doc(hidden)] pub enum DirectDebit {
    Paid,
    Unpaid,
    Failed,
}

#[doc(hidden)] pub fn consume_or_mark_unpaid(waitable: Option<HANDLE>) -> DirectDebit {
    let Some(object) = waitable else {
        return DirectDebit::Paid;
    };
    match poll_once(object) {
        PollOnce::Signalled => DirectDebit::Paid,
        PollOnce::TimedOut => DirectDebit::Unpaid,
        PollOnce::Failed => DirectDebit::Failed,
    }
}

/// Duplicated kernel handle representing the identity of the DXGI waitable semaphore currently
/// bound to [`super::Slot`]. Kept alive across all non-`Free` states so `CompareObjectHandles`
/// preserves claims and debt across in-place `ResizeBuffers` handles while resetting cleanly when
/// the swap chain is replaced (even if Win32 recycles the numeric `HANDLE` value).
#[doc(hidden)] pub struct BoundHandle(HANDLE);

impl BoundHandle {
    #[doc(hidden)] pub fn duplicate_from(object: HANDLE) -> Option<Self> {
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a live waitable handle of this process into this process.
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
        (ok != 0).then(|| Self(dup))
    }

    #[doc(hidden)] pub fn matches_object(&self, object: HANDLE) -> bool {
        // SAFETY: `self.0` is a live duplicated handle owned by `self`; `CompareObjectHandles`
        // (Windows 10+) returns non-zero iff both handles refer to the same kernel object.
        unsafe { CompareObjectHandles(self.0, object) != 0 }
    }
}

impl Drop for BoundHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `DuplicateHandle` and is exclusively owned by `self`.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Shared state handed to the Win32 thread-pool wait callback (`tp_wait_callback`).
#[doc(hidden)] pub struct TpContext {
    #[doc(hidden)] pub wake: SlotWake,
    /// Ticket armed for the active wait cycle (`0` when disarmed; bit 63 suppresses wake during
    /// `disarm` while keeping the ticket intact so `WAIT_OBJECT_0` still records `completed`).
    #[doc(hidden)] pub armed_ticket: AtomicU64,
    /// Packed `(ticket, outcome)` written before `wake(ticket)` fires.
    #[doc(hidden)] pub completed: AtomicU64,
}

impl TpContext {
    #[doc(hidden)] pub fn new(wake: SlotWake) -> Self {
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
#[doc(hidden)] pub struct ReusableTpWait {
    #[doc(hidden)] pub tp: PTP_WAIT,
    #[doc(hidden)] pub dup: HANDLE,
    context: *mut TpContext,
}

impl ReusableTpWait {
    #[doc(hidden)] pub fn new(object: HANDLE, wake: SlotWake) -> Option<Self> {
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

    #[doc(hidden)] pub fn matches_object(&self, object: HANDLE) -> bool {
        // SAFETY: `self.dup` is a live duplicated handle owned by `self` and `object` is the
        // swap chain's live waitable handle. `CompareObjectHandles` (Windows 10+) returns
        // non-zero iff both handles refer to the same underlying kernel object.
        unsafe { CompareObjectHandles(self.dup, object) != 0 }
    }

    #[doc(hidden)] pub fn context(&self) -> &TpContext {
        // SAFETY: `self.context` is a live `Box<TpContext>` allocated in `new` and freed only in
        // `Drop` after `WaitForThreadpoolWaitCallbacks(self.tp, 1)` returns.
        unsafe { &*self.context }
    }

    #[doc(hidden)] pub fn arm(&mut self, ticket: u64, timeout_ms: u32) {
        self.context().armed_ticket.store(ticket, Ordering::Release);
        let timeout = relative_filetime(timeout_ms);
        let pft = timeout
            .as_ref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `self.tp` and `self.dup` are live handles owned by `self`; `pft` points to the
        // stack `FILETIME` for the duration of `SetThreadpoolWait` (which copies it before
        // returning) or is null for an infinite wait.
        unsafe {
            SetThreadpoolWait(self.tp, self.dup, pft);
        }
    }

    /// Stops future waits on `self.tp` while letting any already-triggered kernel wait callback
    /// (`cancel_pending = 0`) finish publishing `WAIT_SIGNALLED` into `completed` before clearing
    /// `armed_ticket = 0`. Returns `true` iff `ticket` had already signalled and consumed a
    /// semaphore permit.
    #[doc(hidden)] pub fn disarm(&mut self, ticket: u64) -> bool {
        // Keep `ticket` intact with `SUPPRESS_WAKE_BIT` so any in-flight or queued `WAIT_OBJECT_0`
        // callback still records `(ticket, WAIT_SIGNALLED)` without posting a redundant wake.
        self.context()
            .armed_ticket
            .store(ticket | SUPPRESS_WAKE_BIT, Ordering::Release);
        // SAFETY: `self.tp` is live; passing a null handle and null timeout prevents future waits
        // from triggering, and `WaitForThreadpoolWaitCallbacks(..., 0)` waits for any already-
        // triggered callback to finish publishing `completed` without cancelling it.
        unsafe {
            SetThreadpoolWait(self.tp, std::ptr::null_mut(), std::ptr::null());
            WaitForThreadpoolWaitCallbacks(self.tp, 0);
        }
        self.context().armed_ticket.store(0, Ordering::Release);
        unpack_result(self.context().completed.load(Ordering::Acquire)) == (ticket, WAIT_SIGNALLED)
    }

    fn disarm_for_drop(&mut self) {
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

impl Drop for ReusableTpWait {
    fn drop(&mut self) {
        self.disarm_for_drop();
        // SAFETY: `disarm_for_drop()` has cancelled pending callbacks and waited for every running
        // callback to return, so `self.tp`, `self.context`, and `self.dup` have no concurrent users.
        unsafe {
            CloseThreadpoolWait(self.tp);
            drop(Box::from_raw(self.context));
            CloseHandle(self.dup);
        }
    }
}

#[doc(hidden)] pub unsafe extern "system" fn tp_wait_callback(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _wait: PTP_WAIT,
    wait_result: u32,
) {
    // SAFETY: `context` is the `Box<TpContext>` allocated by `ReusableTpWait::new`, guaranteed to
    // outlive every callback invocation because `Drop` waits for all callbacks to finish first.
    let ctx = unsafe { &*(context.cast::<TpContext>()) };
    let raw = ctx.armed_ticket.load(Ordering::Acquire);
    let ticket = raw & MAX_TICKET;
    if ticket == 0 {
        return;
    }
    let outcome = match wait_result {
        WAIT_OBJECT_0 => WAIT_SIGNALLED,
        WAIT_TIMEOUT => WAIT_TIMED_OUT,
        _ => WAIT_FAILED_OUTCOME,
    };
    ctx.completed
        .store(pack_result(ticket, outcome), Ordering::Release);
    if (raw & SUPPRESS_WAKE_BIT) == 0 {
        let _ = run_wake_guarded_ticket(ctx.wake.as_ref(), ticket);
    }
}

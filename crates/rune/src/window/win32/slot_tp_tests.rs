#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
mod win32 {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateSemaphoreW, GetCurrentProcess, PTP_WAIT, ReleaseSemaphore,
    };

    use super::super::{
        CameBack, Slot, SlotState, SlotWake, Take, relative_filetime, timeout_budget,
    };

    struct Semaphore(HANDLE);

    impl Semaphore {
        fn new(initial: i32, max: i32) -> Self {
            // SAFETY: anonymous semaphore owned by this test guard.
            let handle =
                unsafe { CreateSemaphoreW(std::ptr::null(), initial, max, std::ptr::null()) };
            assert!(!handle.is_null());
            Self(handle)
        }

        fn duplicate(&self) -> Self {
            let mut copy: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicates a live semaphore handle into this process, modelling DXGI's
            // `GetFrameLatencyWaitableObject` returning a new handle to the same kernel semaphore
            // after `ResizeBuffers`.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    self.0,
                    GetCurrentProcess(),
                    &mut copy,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            assert_ne!(ok, 0);
            Self(copy)
        }

        fn release(&self, count: i32) {
            // SAFETY: releases `count` units on the live semaphore.
            let ok = unsafe { ReleaseSemaphore(self.0, count, std::ptr::null_mut()) };
            assert_ne!(ok, 0);
        }
    }

    impl Drop for Semaphore {
        fn drop(&mut self) {
            // SAFETY: closes the semaphore handle created in `Semaphore::new` or `duplicate`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn ticket_wake() -> (SlotWake, mpsc::Receiver<u64>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake: SlotWake = Arc::new(move |ticket| {
            let guard = tx.lock().unwrap_or_else(|e| e.into_inner());
            guard.send(ticket).ok();
        });
        (wake, rx)
    }

    #[test]
    fn relative_filetime_encodes_immediate_relative_and_infinite_timeouts() {
        let immediate = relative_filetime(0).expect("0 ms encodes a zero FILETIME");
        assert_eq!((immediate.dwLowDateTime, immediate.dwHighDateTime), (0, 0));

        let wait_100ms = relative_filetime(100).expect("100 ms encodes a negative relative FILETIME");
        let packed = (u64::from(wait_100ms.dwHighDateTime) << 32) | u64::from(wait_100ms.dwLowDateTime);
        assert_eq!(packed as i64, -1_000_000, "100 ms must be -1_000_000 in 100 ns units");

        assert!(relative_filetime(u32::MAX).is_none(), "u32::MAX must map to NULL (INFINITE)");
    }

    #[test]
    fn slot_state_transitions_free_owed_ready_free_without_double_taking_semaphore() {
        let (wake, _rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        assert_eq!(slot.state(), SlotState::Free);

        // A count-1 semaphore models DXGI already having room for the next frame right after
        // `presented()`.
        let sem = Semaphore::new(1, 64);

        // `arm_after_present` while already `Free` draws immediately without touching the semaphore.
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Free);

        // Present -> `Owed`, then post-present poll claims the lone semaphore unit and enters `Ready`.
        slot.presented();
        assert_eq!(slot.state(), SlotState::Owed { timeouts: 0, probes: 0 });
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);

        // Re-calling `arm_after_present` while `Ready` keeps `Ready` without re-polling.
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);

        // `gate()` consumes `Ready -> Free` WITHOUT calling `WaitForSingleObject`, even though the
        // semaphore count is now 0 (so a double-take would wrongly return `Take::Later`).
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Free);

        // The next presented frame sees the semaphore at count 0 and arms `Waiting(ticket)`.
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        assert!(matches!(slot.state(), SlotState::Waiting { ticket, timeouts: 0, probes: 0 } if ticket >= 1));
        slot.reset();
    }

    #[test]
    fn slot_reuses_persistent_tp_wait_and_advances_monotonic_tickets_across_cycles() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);
        let resized = sem.duplicate();

        // Cycle 1: `Free -> Owed -> Waiting(t1) -> Ready -> Free` using infinite timeout so CI
        // scheduling jitter cannot turn a signal test into a timeout.
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t1 = slot.active_ticket().expect("cycle 1 ticket");
        let tp1 = slot.tp_wait_raw().expect("cycle 1 PTP_WAIT");
        assert!(slot.tp_matches_handle(sem.0));
        assert_eq!(slot.state(), SlotState::Waiting { ticket: t1, timeouts: 0, probes: 0 });

        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("cycle 1 wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::Ready);
        assert_eq!(slot.state(), SlotState::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Free);

        // Cycle 2 on the same swap-chain handle reuses the exact same `PTP_WAIT` and duplicated
        // handle while advancing the monotonic ticket.
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t2 = slot.active_ticket().expect("cycle 2 ticket");
        assert!(t2 > t1, "tickets must advance monotonically ({t1} -> {t2})");
        assert_eq!(slot.tp_wait_raw(), Some(tp1), "same swap-chain handle must reuse PTP_WAIT");
        assert!(slot.tp_matches_handle(sem.0));

        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("cycle 2 wake"), t2);
        assert_eq!(slot.came_back(t2), CameBack::Ready);
        assert_eq!(slot.state(), SlotState::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Free);

        // Cycle 3 after `ResizeBuffers` (new numeric HANDLE pointing to the same kernel semaphore)
        // still matches via `CompareObjectHandles` and reuses the same `PTP_WAIT`.
        slot.presented();
        slot.reconfigured(true);
        assert_eq!(slot.arm_after_present_with_timeout(Some(resized.0), u32::MAX), Take::Later);
        let t3 = slot.active_ticket().expect("cycle 3 ticket");
        assert!(t3 > t2);
        assert_eq!(slot.tp_wait_raw(), Some(tp1), "ResizeBuffers handle to same kernel semaphore must reuse PTP_WAIT");
        assert!(slot.tp_matches_handle(resized.0));

        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("cycle 3 wake"), t3);
        assert_eq!(slot.came_back(t3), CameBack::Ready);
        slot.reset();
    }

    #[test]
    fn slot_ignores_stale_zero_and_future_tickets_without_disturbing_active_wait() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        // Complete cycle 1 so we have a genuine earlier ticket `t1`.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t1 = slot.active_ticket().expect("cycle 1 ticket");
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("cycle 1 wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);

        // Arm cycle 2 (`t2`) and deliver stale (`0`, `t1`), future (`t2 + 10`), and premature (`t2`)
        // tickets while the wait is still pending: all must be O(1) `Stale` no-ops.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t2 = slot.active_ticket().expect("cycle 2 ticket");
        assert!(t2 > t1);
        assert_eq!(slot.came_back(0), CameBack::Stale);
        assert_eq!(slot.came_back(t1), CameBack::Stale);
        assert_eq!(slot.came_back(t2 + 10), CameBack::Stale);
        assert_eq!(slot.came_back(t2), CameBack::Stale);
        assert_eq!(slot.state(), SlotState::Waiting { ticket: t2, timeouts: 0, probes: 0 });

        // The live wait for `t2` still completes normally when the semaphore signals.
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("cycle 2 wake"), t2);
        assert_eq!(slot.came_back(t2), CameBack::Ready);
        assert_eq!(slot.state(), SlotState::Ready);
        slot.reset();
    }

    #[test]
    fn slot_reset_and_closed_handle_replacement_detect_new_kernel_object() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem_a = Semaphore::new(0, 64);

        // Arm on `sem_a`, then `reset()`: drops `ReusableTpWait`, returns to `Free`, and rejects
        // the pre-reset ticket even after a new wait is armed.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem_a.0), u32::MAX), Take::Later);
        let t_before_reset = slot.active_ticket().expect("pre-reset ticket");
        assert!(slot.tp_matches_handle(sem_a.0));

        slot.reset();
        assert_eq!(slot.state(), SlotState::Free);
        assert!(slot.tp_wait_raw().is_none());
        assert!(!slot.tp_matches_handle(sem_a.0));
        assert_eq!(slot.came_back(t_before_reset), CameBack::Stale);

        // Re-arm on `sem_a`, complete it, close `sem_a`, and immediately create a fresh semaphore
        // `sem_b` (which Win32 frequently allocates at the recycled numeric HANDLE value).
        // `CompareObjectHandles` compares the underlying kernel objects, so `Slot` must detect
        // the new semaphore and wake when `sem_b` signals rather than waiting on the closed one.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem_a.0), u32::MAX), Take::Later);
        let t_a = slot.active_ticket().expect("post-reset ticket");
        assert!(t_a > t_before_reset);
        assert_eq!(slot.came_back(t_before_reset), CameBack::Stale);
        sem_a.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("sem_a wake"), t_a);
        assert_eq!(slot.came_back(t_a), CameBack::Ready);
        assert_eq!(slot.take_persistent(Some(sem_a.0)), Take::Draw);

        drop(sem_a);
        let sem_b = Semaphore::new(0, 64);
        assert!(!slot.tp_matches_handle(sem_b.0), "CompareObjectHandles must distinguish a new kernel semaphore even if the numeric HANDLE was recycled");

        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem_b.0), u32::MAX), Take::Later);
        let t_b = slot.active_ticket().expect("sem_b ticket");
        assert!(t_b > t_a);
        assert!(slot.tp_matches_handle(sem_b.0));
        sem_b.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("sem_b wake"), t_b);
        assert_eq!(slot.came_back(t_b), CameBack::Ready);
        slot.reset();
    }

    #[test]
    fn slot_preserves_exponential_backoff_probe_timeouts_across_reused_tp_wait() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        let step_timeout = |slot: &mut Slot| -> (CameBack, PTP_WAIT) {
            assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
            let ticket = slot.active_ticket().expect("timeout ticket");
            let tp_raw = slot.tp_wait_raw().expect("reusable PTP_WAIT");
            let got = rx.recv_timeout(Duration::from_secs(2)).expect("timeout wake");
            assert_eq!(got, ticket);
            (slot.came_back(ticket), tp_raw)
        };

        // First probe arrives after `timeout_budget(0)` (50) timeouts while reusing one `PTP_WAIT`.
        slot.presented();
        let (first, tp_initial) = step_timeout(&mut slot);
        assert_eq!(first, CameBack::TimedOut);
        assert_eq!(slot.state(), SlotState::Owed { timeouts: 1, probes: 0 });
        for expected_timeouts in 2..timeout_budget(0) {
            let (out, tp_now) = step_timeout(&mut slot);
            assert_eq!(out, CameBack::TimedOut);
            assert_eq!(tp_now, tp_initial, "timeout re-arms must reuse the same PTP_WAIT");
            assert_eq!(slot.state(), SlotState::Owed { timeouts: expected_timeouts, probes: 0 });
        }
        let (probe_1, tp_now) = step_timeout(&mut slot);
        assert_eq!(probe_1, CameBack::Probe);
        assert_eq!(tp_now, tp_initial);
        assert_eq!(slot.state(), SlotState::Probing { probes: 1 });
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);

        // Presenting the unconfirmed probe preserves `probes = 1` and doubles the budget to 100.
        slot.presented();
        assert_eq!(slot.state(), SlotState::Owed { timeouts: 0, probes: 1 });
        for _ in 0..(timeout_budget(1) - 1) {
            let (out, tp_cur) = step_timeout(&mut slot);
            assert_eq!(out, CameBack::TimedOut);
            assert_eq!(tp_cur, tp_initial);
        }
        let (probe_2, tp_cur) = step_timeout(&mut slot);
        assert_eq!(probe_2, CameBack::Probe);
        assert_eq!(tp_cur, tp_initial);
        assert_eq!(slot.state(), SlotState::Probing { probes: 2 });

        // Calling `presented()` directly while `Waiting` safely disarms the in-flight wait and
        // resets to `Owed { timeouts: 0, probes: 0 }`.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.presented();
        assert_eq!(slot.state(), SlotState::Owed { timeouts: 0, probes: 0 });
        slot.reset();
    }
}

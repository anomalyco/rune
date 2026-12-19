#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
mod win32 {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use rune_win32::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    };
    use rune_win32::Win32::System::Threading::{
        CreateSemaphoreW, GetCurrentProcess, PTP_WAIT, ReleaseSemaphore,
    };

    use super::super::{
        CameBack, OwedWait, Slot, SlotState, SlotWake, Take, WaitKind, relative_filetime,
        timeout_budget,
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
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 });
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);

        // Re-calling `arm_after_present` while `Ready` keeps `Ready` without re-polling.
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);

        // `gate()` consumes `Ready -> Claimed` WITHOUT calling `WaitForSingleObject`, even though
        // the semaphore count is now 0 (so a double-take would wrongly return `Take::Later`).
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);

        // The next presented frame sees the semaphore at count 0 and arms `Waiting(ticket)`.
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        assert!(matches!(
            slot.state(),
            SlotState::Waiting {
                ticket,
                kind: WaitKind::Normal { timeouts: 0, probes: 0, surplus: 0 },
                ..
            } if ticket >= 1
        ));
        slot.reset();
    }

    #[test]
    fn slot_reuses_persistent_tp_wait_and_advances_monotonic_tickets_across_cycles() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);
        let resized = sem.duplicate();

        // Cycle 1: `Free -> Owed -> Waiting(t1) -> Ready -> Claimed` using infinite timeout so CI
        // scheduling jitter cannot turn a signal test into a timeout.
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t1 = slot.active_ticket().expect("cycle 1 ticket");
        let tp1 = slot.tp_wait_raw().expect("cycle 1 PTP_WAIT");
        assert!(slot.tp_matches_handle(sem.0));
        assert!(matches!(
            slot.state(),
            SlotState::Waiting {
                ticket,
                kind: WaitKind::Normal { timeouts: 0, probes: 0, surplus: 0 },
                ..
            } if ticket == t1
        ));

        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("cycle 1 wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::Ready);
        assert_eq!(slot.state(), SlotState::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);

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
        assert_eq!(slot.state(), SlotState::Claimed);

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
        assert!(matches!(
            slot.state(),
            SlotState::Waiting {
                ticket,
                kind: WaitKind::Normal { timeouts: 0, probes: 0, surplus: 0 },
                ..
            } if ticket == t2
        ));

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
        assert!(matches!(
            slot.state(),
            SlotState::Owed { wait: OwedWait::Continuing { timeouts: 1, .. }, probes: 0, surplus: 0 }
        ));
        for expected_timeouts in 2..timeout_budget(0) {
            let (out, tp_now) = step_timeout(&mut slot);
            assert_eq!(out, CameBack::TimedOut);
            assert_eq!(tp_now, tp_initial, "timeout re-arms must reuse the same PTP_WAIT");
            assert!(matches!(
                slot.state(),
                SlotState::Owed { wait: OwedWait::Continuing { timeouts, .. }, probes: 0, surplus: 0 }
                    if timeouts == expected_timeouts
            ));
        }
        let (probe_1, tp_now) = step_timeout(&mut slot);
        assert_eq!(probe_1, CameBack::Probe);
        assert_eq!(tp_now, tp_initial);
        assert_eq!(slot.state(), SlotState::Probing { probes: 1, surplus: 0 });
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);

        // Presenting the unconfirmed probe preserves `probes = 1`, records 1 surplus count, and
        // doubles the budget to 100.
        slot.presented();
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 1, surplus: 1 });
        for _ in 0..(timeout_budget(1) - 1) {
            let (out, tp_cur) = step_timeout(&mut slot);
            assert_eq!(out, CameBack::TimedOut);
            assert_eq!(tp_cur, tp_initial);
        }
        let (probe_2, tp_cur) = step_timeout(&mut slot);
        assert_eq!(probe_2, CameBack::Probe);
        assert_eq!(tp_cur, tp_initial);
        assert_eq!(slot.state(), SlotState::Probing { probes: 2, surplus: 1 });

        // Calling `presented()` directly while `Waiting` safely disarms the in-flight wait and
        // resets timeouts/probes while keeping any outstanding probe surplus.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.presented();
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 2 });
        slot.reset();
    }

    #[test]
    fn slot_allows_two_in_flight_permits_blocks_third_and_preserves_idle_overlap() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        // Models a fresh DX12 swap chain with `SetMaximumFrameLatency(2)` (`BufferCount = 3`).
        let sem = Semaphore::new(2, 64);

        // Frame 1 at rest: claims 1 of 2 permits immediately (0 queued frames ahead).
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        assert_eq!(slot.last_wait_us(), None);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 });

        // Frame 2 overlaps CPU work while Frame 1 is still in flight on GPU/DWM (1 -> 0).
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.presented_handle(Some(sem.0));

        // With 2 frames in flight, Frame 3 blocks asynchronously until Frame 1 retires.
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t1 = slot.active_ticket().expect("frame 3 wait ticket");

        // Frame 1 retires -> wakes Frame 3 -> Frame 3 draws and presents (Frames 2 & 3 in flight).
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("frame 3 wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::Ready);
        assert!(slot.last_wait_us().is_some());
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));

        // Window goes idle (no `arm_after_present`); both in-flight frames retire -> count = 2.
        sem.release(2);

        // Wake from rest (Frame 4): consumes 1 permit (2 -> 1), leaving 1 permit for overlap.
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.last_wait_us(), None, "unblocked wake from idle must clear prior wait time");
        slot.presented_handle(Some(sem.0));

        // Continuous motion resumes immediately on Frame 5 (1 -> 0), then Frame 6 waits.
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.reset();
    }

    #[test]
    fn slot_enforces_one_in_flight_permit_for_frame_latency_one() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        // Models explicit `.frame_latency(1)` (`BufferCount = 2`).
        let sem = Semaphore::new(1, 64);

        // Frame 1 consumes the lone permit (1 -> 0) and presents.
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.presented_handle(Some(sem.0));

        // Frame 2 must wait immediately until Frame 1 retires.
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t1 = slot.active_ticket().expect("frame 2 wait ticket");
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("frame 2 wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.reset();
    }

    #[test]
    fn slot_handles_rebind_replacement_handover_present_and_quiet_skip_without_drift() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);

        // 1. Direct handover present from `Free` debits 1 permit (2 -> 1) so no surplus leaks.
        let sem = Semaphore::new(2, 64);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 });
        // Handover frame retires -> count returns to 2.
        sem.release(1);

        // 2. Unchanged quiet skip holds `Claimed` without double-taking the semaphore.
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw); // 2 -> 1
        assert_eq!(slot.state(), SlotState::Claimed);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw); // still 1 (no double take)
        slot.presented_handle(Some(sem.0)); // 1 in flight, count = 1
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw); // 1 -> 0
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0)); // 2 in flight, count = 0

        // 3. In-place ResizeBuffers (`reconfigured(true)`, duplicated handle) keeps Waiting,
        //    whereas a replaced kernel semaphore drops the stale wait and claims the new swap chain.
        let resized = sem.duplicate();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let old_ticket = slot.active_ticket().expect("waiting ticket");
        slot.reconfigured(true);
        assert_eq!(slot.take_persistent(Some(resized.0)), Take::Later);

        let replaced = Semaphore::new(2, 64);
        assert_eq!(slot.take_persistent(Some(replaced.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        assert_eq!(slot.came_back(old_ticket), CameBack::Stale);
        // Verify `replaced` had exactly 1 permit debited (1 remaining for frame 2, then blocks).
        slot.presented_handle(Some(replaced.0));
        assert_eq!(slot.arm_after_present(Some(replaced.0)), Take::Draw);
        assert_eq!(slot.take_persistent(Some(replaced.0)), Take::Draw);
        slot.presented_handle(Some(replaced.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(replaced.0), u32::MAX), Take::Later);
        let new_ticket = slot.active_ticket().expect("new swap chain ticket");
        replaced.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("new wake"), new_ticket);
        assert_eq!(slot.came_back(new_ticket), CameBack::Ready);
        slot.reset();
    }

    #[test]
    fn slot_records_wait_duration_in_microseconds_and_clears_on_unblocked_draw_or_reset() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        assert_eq!(slot.last_wait_us(), None);
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let ticket = slot.active_ticket().expect("waiting ticket");
        std::thread::sleep(Duration::from_millis(15));
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("wait wake"), ticket);
        assert_eq!(slot.came_back(ticket), CameBack::Ready);

        let waited = slot.last_wait_us().expect("signalled wait must record elapsed microseconds");
        assert!(waited >= 1_000, "expected >= 1 ms wait duration, got {waited} us");

        // Preserved across `Ready -> Claimed` so the woken frame can read it, then consumed once.
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.last_wait_us(), Some(waited));
        assert_eq!(slot.take_last_wait_us(), Some(waited));
        assert_eq!(slot.take_last_wait_us(), None);

        // If unconsumed, a subsequent unblocked poll or `reset()` clears the stale wait duration.
        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t2 = slot.active_ticket().expect("second ticket");
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("second wake"), t2);
        assert_eq!(slot.came_back(t2), CameBack::Ready);
        assert!(slot.last_wait_us().is_some());
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented();
        sem.release(1);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.last_wait_us(), None, "unblocked draw must clear previous wait duration");

        slot.presented();
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t3 = slot.active_ticket().expect("third ticket");
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("third wake"), t3);
        assert_eq!(slot.came_back(t3), CameBack::Ready);
        assert!(slot.last_wait_us().is_some());
        slot.reset();
        assert_eq!(slot.last_wait_us(), None, "reset must clear wait duration");
    }

    #[test]
    fn slot_drains_only_unpaid_probe_surplus_while_preserving_second_permit() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        // Drive one fallback probe draw (`surplus = 1`) while the swap chain is saturated.
        slot.presented();
        for _ in 0..(timeout_budget(0) - 1) {
            assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
            let ticket = slot.active_ticket().expect("timeout ticket");
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("timeout wake"), ticket);
            assert_eq!(slot.came_back(ticket), CameBack::TimedOut);
        }
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
        let probe_ticket = slot.active_ticket().expect("probe ticket");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("probe wake"), probe_ticket);
        assert_eq!(slot.came_back(probe_ticket), CameBack::Probe);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented();
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 1, surplus: 1 });

        // GPU catches up and retires all 3 frames (2 legitimate + 1 unpaid probe = count 3).
        // Next draw repays the 1 surplus AND claims 1 permit (3 -> 1), leaving 1 permit for the
        // 2nd in-flight frame and blocking the 3rd.
        sem.release(3);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.reset();
    }

    /// Regression test for single-release repayment: with `surplus = 1`, releasing permits one
    /// at a time must first pay off `surplus` (`1 -> 0`) without authorizing a draw, and only
    /// grant `Take::Draw` on the subsequent release while preserving 2-frame overlap once settled.
    #[test]
    fn slot_repays_probe_surplus_one_release_at_a_time_before_granting_draw() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        let drive_one_probe = |slot: &mut Slot| {
            for _ in 0..(timeout_budget(0) - 1) {
                assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
                let t = slot.active_ticket().expect("timeout ticket");
                assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("timeout wake"), t);
                assert_eq!(slot.came_back(t), CameBack::TimedOut);
            }
            assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
            let t = slot.active_ticket().expect("probe ticket");
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("probe wake"), t);
            assert_eq!(slot.came_back(t), CameBack::Probe);
            assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
            slot.presented_handle(Some(sem.0));
            assert_eq!(
                slot.state(),
                SlotState::Owed { wait: OwedWait::Fresh, probes: 1, surplus: 1 }
            );
        };

        // Path A: `Waiting` -> single release repays `surplus: 1 -> 0` (`CameBack::DebtPaid`),
        // must NOT draw until a second release arrives.
        slot.presented();
        drive_one_probe(&mut slot);
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t1 = slot.active_ticket().expect("debt wait ticket");
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("debt wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::DebtPaid);
        assert!(matches!(
            slot.state(),
            SlotState::Owed { wait: OwedWait::AfterDebtPaid { .. }, probes: 0, surplus: 0 }
        ));
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t2 = slot.active_ticket().expect("draw wait ticket");
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("draw wake"), t2);
        assert_eq!(slot.came_back(t2), CameBack::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.presented_handle(Some(sem.0));

        // Path B: `Owed` direct poll -> 1 release pays `surplus: 1 -> 0` and returns `Take::Later`,
        // then 2nd release grants `CameBack::Ready` / `Take::Draw`.
        drive_one_probe(&mut slot);
        sem.release(1);
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t3 = slot.active_ticket().expect("post-repay wait ticket");
        assert!(matches!(
            slot.state(),
            SlotState::Waiting { ticket, kind: WaitKind::AfterDebtPaid { .. }, .. } if ticket == t3
        ));
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("post-repay wake"), t3);
        assert_eq!(slot.came_back(t3), CameBack::Ready);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));

        // Once idle (both in-flight frames retire -> count = 2), 2-frame overlap works normally.
        sem.release(2);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw); // 2 -> 1
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw); // 1 -> 0
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.reset();
    }

    /// Verifies that claims, `Ready`, and `surplus` debt bind strictly to kernel-object identity
    /// (`CompareObjectHandles`): a duplicate handle preserves them, while a different semaphore
    /// resets stale claims and debt cleanly.
    #[test]
    fn slot_binds_claims_and_surplus_to_kernel_object_identity() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);

        // 1. `Claimed` preserved across duplicate handle to A, reset when switching to B.
        let sem_a = Semaphore::new(2, 64);
        let sem_a_dup = sem_a.duplicate();
        let sem_b = Semaphore::new(2, 64);
        assert_eq!(slot.take_persistent(Some(sem_a.0)), Take::Draw); // A: 2 -> 1
        assert_eq!(slot.state(), SlotState::Claimed);
        assert_eq!(slot.take_persistent(Some(sem_a_dup.0)), Take::Draw); // same object: no double take
        assert_eq!(slot.take_persistent(Some(sem_b.0)), Take::Draw); // B: 2 -> 1 (stale claim dropped)
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.presented_handle(Some(sem_b.0));
        assert_eq!(slot.arm_after_present(Some(sem_b.0)), Take::Draw); // B: 1 -> 0
        assert_eq!(slot.take_persistent(Some(sem_b.0)), Take::Draw);
        slot.presented_handle(Some(sem_b.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem_b.0), u32::MAX), Take::Later);
        slot.reset();

        // 2. `Owed { surplus: 1 }` preserved across duplicate handle to A, cleared on fresh B.
        let debt_a = Semaphore::new(0, 64);
        let debt_a_dup = debt_a.duplicate();
        slot.presented_handle(Some(debt_a.0)); // Free + unsignalled -> Owed { surplus: 1 }
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 1 });
        // Duplicate handle still owes `surplus = 1`: 1 release only pays debt -> `Take::Later`.
        debt_a.release(1);
        assert_eq!(slot.take_persistent_with_timeout(Some(debt_a_dup.0), u32::MAX), Take::Later);
        let t_a = slot.active_ticket().expect("debt_a wait");
        debt_a.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("debt_a wake"), t_a);
        assert_eq!(slot.came_back(t_a), CameBack::Ready);
        slot.reset();

        // Now repeat with `surplus = 1` on `debt_a`, then switch to a fresh `sem_c` (count 2):
        // `sem_c` must NOT inherit `debt_a`'s surplus and keeps both of its permits.
        slot.presented_handle(Some(debt_a.0));
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 1 });
        let sem_c = Semaphore::new(2, 64);
        assert_eq!(slot.take_persistent(Some(sem_c.0)), Take::Draw); // C: 2 -> 1 (surplus cleared!)
        slot.presented_handle(Some(sem_c.0));
        assert_eq!(slot.arm_after_present(Some(sem_c.0)), Take::Draw); // C: 1 -> 0
        assert_eq!(slot.take_persistent(Some(sem_c.0)), Take::Draw);
        slot.presented_handle(Some(sem_c.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem_c.0), u32::MAX), Take::Later);

        // 3. `presented_handle` on a new kernel object while `Claimed` on old object resets and
        //    debits the new object rather than treating the old claim as paying for it.
        let sem_d = Semaphore::new(2, 64);
        let sem_e = Semaphore::new(2, 64);
        slot.reset();
        assert_eq!(slot.take_persistent(Some(sem_d.0)), Take::Draw); // D: 2 -> 1
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.presented_handle(Some(sem_e.0)); // E != D: debits E (2 -> 1)
        assert_eq!(slot.arm_after_present(Some(sem_e.0)), Take::Draw); // E: 1 -> 0
        assert_eq!(slot.take_persistent(Some(sem_e.0)), Take::Draw);
        slot.presented_handle(Some(sem_e.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem_e.0), u32::MAX), Take::Later);
        slot.reset();
    }

    /// Verifies that `ReusableTpWait::disarm` lets an already-triggered `WAIT_OBJECT_0` callback
    /// publish `WAIT_SIGNALLED` (`cancel_pending = 0`) before reconciling a direct present while
    /// `Waiting`, preventing double-debiting a remaining permit.
    #[test]
    fn slot_direct_present_while_waiting_reconciles_signalled_wait_without_double_debit() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        // Arm `Waiting` on a full swap chain, then release 2 permits: the threadpool wait takes
        // 1 (leaving 1 permit in `sem`). Calling `presented_handle` directly while `Waiting`
        // must reconcile that already-consumed permit and NOT steal the remaining 1 permit.
        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let ticket = slot.active_ticket().expect("armed wait ticket");
        sem.release(2);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("signal wake"), ticket);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 });
        assert_eq!(slot.came_back(ticket), CameBack::Stale);
        // The untouched 2nd permit is still available for the next frame, and the one after waits.
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);

        // Contrast: direct present while `Waiting` on a still-unsignalled semaphore marks unpaid.
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 1 });
        slot.reset();

        // Race-window stress: release 2 permits and call `presented_handle` immediately without
        // waiting for the wake channel. Regardless of whether `SetThreadpoolWait` cancelled before
        // trigger (direct debit `2 -> 1`) or the callback already consumed `2 -> 1` (reconciled
        // via `cancel_pending = 0`), exactly 1 permit must remain every iteration.
        for _ in 0..16 {
            let race_sem = Semaphore::new(0, 64);
            slot.presented();
            assert_eq!(slot.take_persistent_with_timeout(Some(race_sem.0), u32::MAX), Take::Later);
            race_sem.release(2);
            slot.presented_handle(Some(race_sem.0));
            assert_eq!(
                slot.state(),
                SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 0 }
            );
            assert_eq!(slot.arm_after_present(Some(race_sem.0)), Take::Draw);
            assert_eq!(slot.take_persistent(Some(race_sem.0)), Take::Draw);
            slot.presented_handle(Some(race_sem.0));
            assert_eq!(
                slot.arm_after_present_with_timeout(Some(race_sem.0), u32::MAX),
                Take::Later
            );
            slot.reset();
        }
    }

    /// Verifies that `last_wait_us` preserves the original `started` instant across consecutive
    /// `WAIT_MS` timeout re-arms instead of resetting on each re-arm.
    #[test]
    fn slot_preserves_wait_start_across_timeout_rearms() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(0, 64);

        slot.presented();
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 25), Take::Later);
        let t1 = slot.active_ticket().expect("first timeout ticket");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("t1 wake"), t1);
        assert_eq!(slot.came_back(t1), CameBack::TimedOut);
        let SlotState::Owed { wait: OwedWait::Continuing { timeouts: 1, started: s1 }, .. } =
            slot.state()
        else {
            panic!("expected Continuing after first timeout, got {:?}", slot.state());
        };

        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 25), Take::Later);
        let t2 = slot.active_ticket().expect("second timeout ticket");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("t2 wake"), t2);
        assert_eq!(slot.came_back(t2), CameBack::TimedOut);
        let SlotState::Owed { wait: OwedWait::Continuing { timeouts: 2, started: s2 }, .. } =
            slot.state()
        else {
            panic!("expected Continuing after second timeout, got {:?}", slot.state());
        };
        assert_eq!(s2, s1, "timeout re-arms must preserve original wait-start instant");

        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t3 = slot.active_ticket().expect("final signal ticket");
        std::thread::sleep(Duration::from_millis(15));
        sem.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("t3 wake"), t3);
        assert_eq!(slot.came_back(t3), CameBack::Ready);
        let waited = slot.last_wait_us().expect("signalled wait records full stall duration");
        assert!(
            waited >= 35_000,
            "expected continuous stall >= 35 ms across two 25 ms timeouts + 15 ms, got {waited} us"
        );
        slot.reset();
    }

    /// Verifies (a) `surplus > 64` carries cleanly across turns without discarding debt, and
    /// (b) `.frame_latency(1)` recovers from a permanently lost semaphore signal after
    /// `AfterDebtPaid` times out (while slow-but-not-lost dual signals still preserve debt-first
    /// backpressure).
    #[test]
    fn slot_carries_large_surplus_across_turns_and_recovers_lost_signal_on_latency_one() {
        let (wake, rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);

        // (a) Accumulate `surplus = 70` (> 64 poll cap per turn) on an unsignalled semaphore.
        let large = Semaphore::new(0, 128);
        for _ in 0..70 {
            slot.presented_handle(Some(large.0));
        }
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 0, surplus: 70 });

        // Releasing exactly 70 permits repays 64 on turn 1 (leaving 6) and the final 6 via
        // `came_back` without granting any draw until permit #71 arrives.
        large.release(70);
        assert_eq!(slot.take_persistent_with_timeout(Some(large.0), u32::MAX), Take::Later);
        let t_rem = slot.active_ticket().expect("remaining debt ticket");
        assert!(matches!(
            slot.state(),
            SlotState::Waiting { ticket, kind: WaitKind::Normal { surplus: 6, .. }, .. }
                if ticket == t_rem
        ));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("remaining debt wake"), t_rem);
        assert_eq!(slot.came_back(t_rem), CameBack::DebtPaid);
        assert!(matches!(
            slot.state(),
            SlotState::Owed { wait: OwedWait::AfterDebtPaid { .. }, probes: 0, surplus: 0 }
        ));
        // Permit #71 now grants a clean draw.
        large.release(1);
        assert_eq!(slot.take_persistent(Some(large.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Claimed);
        slot.reset();

        // (b1) `.frame_latency(1)` permanently lost signal: Frame 1 consumes 1 -> 0 and loses its
        // release; Probe Frame 2 retires (1 release -> `DebtPaid` / `AfterDebtPaid`); follow-up
        // wait times out -> recovers cleanly to `Claimed` with `surplus == 0` (no 5 s loop).
        let sem = Semaphore::new(1, 64);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw); // Frame 1: 1 -> 0
        slot.presented_handle(Some(sem.0));
        for _ in 0..(timeout_budget(0) - 1) {
            assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
            let t = slot.active_ticket().expect("timeout ticket");
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("timeout wake"), t);
            assert_eq!(slot.came_back(t), CameBack::TimedOut);
        }
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
        let t_probe = slot.active_ticket().expect("probe ticket");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("probe wake"), t_probe);
        assert_eq!(slot.came_back(t_probe), CameBack::Probe);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw); // Probe Frame 2
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.state(), SlotState::Owed { wait: OwedWait::Fresh, probes: 1, surplus: 1 });

        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        let t_debt = slot.active_ticket().expect("debt wait ticket");
        sem.release(1); // Probe Frame 2 retires; Frame 1's release was permanently lost
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("debt wake"), t_debt);
        assert_eq!(slot.came_back(t_debt), CameBack::DebtPaid);
        assert!(matches!(
            slot.state(),
            SlotState::Owed { wait: OwedWait::AfterDebtPaid { .. }, probes: 0, surplus: 0 }
        ));

        // First 4 `AfterDebtPaid` timeouts stay `TimedOut` (no uncharged permit minted), and the
        // 5th returns `CameBack::RecreateSurface` so the host recreates the swap chain cleanly.
        for step in 0..4 {
            assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
            let t = slot.active_ticket().expect("after-debt timeout ticket");
            assert!(matches!(
                slot.state(),
                SlotState::Waiting { ticket, kind: WaitKind::AfterDebtPaid { timeouts }, .. }
                    if ticket == t && timeouts == step
            ));
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("after-debt timeout"), t);
            assert_eq!(slot.came_back(t), CameBack::TimedOut);
        }
        assert_eq!(slot.take_persistent_with_timeout(Some(sem.0), 0), Take::Later);
        let t_rec = slot.active_ticket().expect("after-debt recreate ticket");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("after-debt recreate"), t_rec);
        assert_eq!(slot.came_back(t_rec), CameBack::RecreateSurface);
        assert!(!matches!(slot.state(), SlotState::Claimed | SlotState::Ready));
        assert!(slot.last_wait_us().is_some());

        // Host swap-chain recreation resets `Slot` with a fresh semaphore (restoring steady 1-in-flight).
        slot.reset();
        let fresh = Semaphore::new(1, 64);
        assert_eq!(slot.take_persistent(Some(fresh.0)), Take::Draw);
        slot.presented_handle(Some(fresh.0));
        fresh.release(1);
        assert_eq!(slot.arm_after_present(Some(fresh.0)), Take::Draw);
        assert_eq!(slot.state(), SlotState::Ready);

        // (b2) Slow-but-not-lost signal arriving AFTER one `AfterDebtPaid` timeout still draws
        // normally without admitting a 2nd frame on `.frame_latency(1)`.
        slot.reset();
        // Presenting with `None` on a fresh `Free` slot stays `Free` (never unbound `Owed`).
        slot.presented_handle(None);
        assert_eq!(slot.state(), SlotState::Free);

        let slow = Semaphore::new(0, 64);
        slot.presented_handle(Some(slow.0)); // surplus = 1
        assert_eq!(slot.take_persistent_with_timeout(Some(slow.0), u32::MAX), Take::Later);
        let t_s1 = slot.active_ticket().expect("slow debt ticket");
        slow.release(1); // 1st signal repays surplus
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("slow debt wake"), t_s1);
        assert_eq!(slot.came_back(t_s1), CameBack::DebtPaid);
        // Simulate a 101 ms slow signal: first `AfterDebtPaid` wait times out cleanly.
        assert_eq!(slot.take_persistent_with_timeout(Some(slow.0), 0), Take::Later);
        let t_to = slot.active_ticket().expect("slow timeout ticket");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("slow timeout"), t_to);
        assert_eq!(slot.came_back(t_to), CameBack::TimedOut);
        // Late 2nd signal arrives on next wait -> normal Ready draw, then blocks on next frame.
        assert_eq!(slot.take_persistent_with_timeout(Some(slow.0), u32::MAX), Take::Later);
        let t_s2 = slot.active_ticket().expect("slow permit ticket");
        slow.release(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("slow permit wake"), t_s2);
        assert_eq!(slot.came_back(t_s2), CameBack::Ready);
        assert_eq!(slot.take_persistent(Some(slow.0)), Take::Draw);
        slot.presented_handle(Some(slow.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(slow.0), u32::MAX), Take::Later);
        slot.reset();
    }

    #[test]
    fn slot_survives_ten_consecutive_unpresented_drops_at_latency_two() {
        let (wake, _rx) = ticket_wake();
        let mut slot = Slot::with_wake(wake);
        let sem = Semaphore::new(2, 64);

        for _ in 0..10 {
            assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
            assert_eq!(slot.state(), SlotState::Claimed);
        }

        // First take debited 1 of 2 permits; the remaining 9 unpresented cycles reused `Claimed`.
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present(Some(sem.0)), Take::Draw);
        assert_eq!(slot.take_persistent(Some(sem.0)), Take::Draw);
        slot.presented_handle(Some(sem.0));
        assert_eq!(slot.arm_after_present_with_timeout(Some(sem.0), u32::MAX), Take::Later);
        slot.reset();
    }
}

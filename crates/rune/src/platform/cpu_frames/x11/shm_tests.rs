use super::*;

#[test]
fn shm_format_validation_checks_endianness_depth_bpp_and_scanline_pad() {
    assert!(validate_shm_format(true, true, 24, 32, 32));
    assert!(validate_shm_format(true, true, 32, 32, 32));
    assert!(validate_shm_format(true, true, 24, 32, 16));
    assert!(validate_shm_format(true, true, 24, 32, 8));

    // Big-endian host or MSB-first X server is rejected.
    assert!(!validate_shm_format(false, true, 24, 32, 32));
    assert!(!validate_shm_format(true, false, 24, 32, 32));
    // Unsupported depths, bpp, or 64-bit scanline padding are rejected.
    assert!(!validate_shm_format(true, true, 16, 32, 32));
    assert!(!validate_shm_format(true, true, 24, 24, 32));
    assert!(!validate_shm_format(true, true, 24, 32, 64));
    assert!(!validate_shm_format(true, true, 24, 32, 0));

    assert!(validate_query_version(1, 0));
    assert!(validate_query_version(1, 2));
    assert!(!validate_query_version(0, 9));
}

#[test]
fn segment_resize_reuses_within_bounds_grows_capped_and_shrinks_oversized() {
    let cap = super::super::MAX_FRAME_BYTES;

    // Zero or oversized frames are rejected.
    assert_eq!(initial_alloc_len(0, cap), None);
    assert_eq!(initial_alloc_len(cap + 4, cap), None);
    assert_eq!(plan_segment_resize(4096, 0, cap), None);
    assert_eq!(plan_segment_resize(4096, cap + 4, cap), None);

    // Small resizes within existing capacity reuse the segment.
    assert_eq!(plan_segment_resize(8 * 1024 * 1024, 6 * 1024 * 1024, cap), Some(SegmentAction::Reuse));
    // Small segments below SHM_MIN_SHRINK_BYTES are not churned on shrink.
    assert_eq!(plan_segment_resize(2 * 1024 * 1024, 256 * 1024, cap), Some(SegmentAction::Reuse));

    // Large >4x shrink replaces with a right-sized page-aligned segment.
    assert_eq!(
        plan_segment_resize(32 * 1024 * 1024, 1024 * 1024, cap),
        Some(SegmentAction::Replace { alloc_len: 1024 * 1024 })
    );

    // Growth adds page-aligned headroom without exceeding MAX_FRAME_BYTES.
    match plan_segment_resize(4 * 1024 * 1024, 6 * 1024 * 1024, cap) {
        Some(SegmentAction::Replace { alloc_len }) => {
            assert!(alloc_len >= 6 * 1024 * 1024);
            assert!(alloc_len <= cap);
            assert_eq!(alloc_len % SHM_ALIGN_BYTES, 0);
        }
        other => panic!("expected Replace on growth, got {other:?}"),
    }
    assert_eq!(
        plan_segment_resize(4 * 1024 * 1024, cap, cap),
        Some(SegmentAction::Replace { alloc_len: cap })
    );
}

#[test]
fn validate_put_rect_enforces_frame_segment_and_protocol_bounds() {
    let size = (1920, 1080);
    let frame_bytes = 1920 * 1080 * 4;

    let ok = validate_put_rect([16, 32, 80, 64], size, frame_bytes).unwrap();
    assert_eq!(
        ok,
        ShmPutRect {
            total_width: 1920,
            total_height: 1080,
            src_x: 16,
            src_y: 32,
            src_width: 64,
            src_height: 32,
            dst_x: 16,
            dst_y: 32,
        }
    );

    // Segment smaller than frame is rejected.
    assert!(validate_put_rect([0, 0, 64, 32], size, frame_bytes - 4).is_none());
    // Empty or out-of-frame rects are rejected.
    assert!(validate_put_rect([10, 10, 10, 20], size, frame_bytes).is_none());
    assert!(validate_put_rect([1900, 0, 1921, 32], size, frame_bytes).is_none());
    // Destination coordinates past i16::MAX are rejected cleanly.
    assert!(validate_put_rect([32_768, 0, 32_770, 1], (40_000, 1), 40_000 * 4).is_none());
}

#[test]
fn shm_state_machine_tracks_completion_wraparound_and_permanent_fallback() {
    let mut state = ShmState::new(ShmStatus::Available);
    assert!(state.is_available());
    assert!(!state.is_in_flight());

    // Submit a 3-rect batch wrapping across u16::MAX (65534, 65535, 0).
    state.on_submitted(0x100, 65_534, 0);
    assert!(state.is_in_flight());

    // Mismatched segment or intermediate sequence does not clear in-flight.
    assert!(!state.on_completion(0x999, 0));
    assert!(!state.on_completion(0x100, 65_535));
    assert!(state.is_in_flight());

    // Matching final sequence clears in-flight cleanly.
    assert!(state.on_completion(0x100, 0));
    assert!(!state.is_in_flight());
    assert!(state.is_available());

    // Unrelated X11 error outside the in-flight sequence range does not disable SHM.
    state.on_submitted(0x100, 10, 12);
    assert!(!state.on_error(false, 9));
    assert!(!state.on_error(false, 13));
    assert!(state.is_available());
    assert!(state.is_in_flight());

    // Sync clears in-flight when completion wasn't delivered yet.
    state.on_sync_result(true);
    assert!(!state.is_in_flight());
    assert!(state.is_available());
    assert!(!state.needs_full_socket_repaint());

    // An X11 error matching a non-final request in a wrapped in-flight batch permanently
    // disables SHM and arms a full socket repaint, while keeping the batch in flight until
    // the final request errors/completes or sync succeeds.
    state.on_submitted(0x100, 65_535, 1);
    assert!(state.on_error(false, 0));
    assert!(state.is_in_flight());
    assert!(!state.can_detach());
    assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    assert!(state.needs_full_socket_repaint());

    // Error on the final request (`last_seq = 1`) confirms the batch is complete.
    assert!(state.on_error(false, 1));
    assert!(!state.is_in_flight());
    assert!(state.can_detach());

    // Subsequent disable calls preserve the original root-cause reason.
    state.disable(DisableReason::AttachFailed);
    assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));

    // ShmBadSeg disables even when no transfer is currently tracked and arms full repaint.
    let mut bad_seg_state = ShmState::new(ShmStatus::Available);
    assert!(bad_seg_state.on_error(true, 42));
    assert_eq!(bad_seg_state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    assert!(bad_seg_state.needs_full_socket_repaint());
}

#[test]
fn async_shm_error_before_sync_finalization_arms_full_socket_repaint() {
    let mut state = ShmState::new(ShmStatus::Available);
    state.on_submitted(0x200, 10, 12);

    // Poll queued X11 errors (e.g. BadMatch at seq 11) BEFORE finalizing sync so the error
    // still matches the in-flight range, disables SHM, and forces a full socket repaint.
    assert!(state.on_error(false, 11));
    assert!(state.is_in_flight());
    assert!(!state.can_detach());
    state.on_sync_result(true);
    assert!(!state.is_available());
    assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    assert!(!state.is_in_flight());
    assert!(!state.has_unconfirmed_in_flight());
    assert!(state.can_detach());
    assert!(state.needs_full_socket_repaint());

    // Clearing after a full socket upload resets the repaint trigger but keeps SHM disabled.
    state.clear_full_socket_repaint();
    assert!(!state.needs_full_socket_repaint());
    assert!(!state.is_available());

    // Direct ShmPutImage submission failure also disables SHM and triggers a full repaint.
    let mut put_fail_state = ShmState::new(ShmStatus::Available);
    put_fail_state.on_put_failed();
    assert_eq!(put_fail_state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    assert!(put_fail_state.needs_full_socket_repaint());
}

#[test]
fn failed_sync_does_not_mark_completion_and_blocks_unsafe_detach() {
    let mut state = ShmState::new(ShmStatus::Available);
    state.on_submitted(0x300, 20, 22);

    // A failed `sync()` while in-flight must NOT pretend the transfer completed.
    state.on_sync_result(false);
    assert!(state.is_in_flight());
    assert!(state.has_unconfirmed_in_flight());
    assert!(!state.is_available());
    assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::SyncFailed));
    assert!(state.needs_full_socket_repaint());

    // Abandoning the segment during safe heap demotion clears in-flight tracking without
    // clearing the pending full socket repaint or re-enabling SHM.
    state.on_segment_abandoned();
    assert!(!state.is_in_flight());
    assert!(!state.has_unconfirmed_in_flight());
    assert!(!state.is_available());
    assert!(state.needs_full_socket_repaint());

    // A failed `sync()` when nothing is in flight does not falsely disable SHM.
    let mut idle = ShmState::new(ShmStatus::Available);
    idle.on_sync_result(false);
    assert!(idle.is_available());
    assert!(!idle.is_in_flight());
    assert!(!idle.has_unconfirmed_in_flight());
    assert!(idle.can_detach());
    assert!(!idle.needs_full_socket_repaint());
}

#[test]
fn non_final_batch_error_followed_by_failed_sync_keeps_pending_and_blocks_detach() {
    let mut state = ShmState::new(ShmStatus::Available);
    state.on_submitted(0x400, 30, 32);

    // Non-final request (seq 31 of 30..=32) gets an async X11 error (e.g. BadMatch):
    // disables SHM and arms a full socket repaint, but MUST NOT clear the pending batch
    // while final request 32 is still unconfirmed.
    assert!(state.on_error(false, 31));
    assert!(state.is_in_flight());
    assert!(!state.can_detach());
    assert!(!state.is_available());
    assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    assert!(state.needs_full_socket_repaint());

    // Subsequent `conn.sync()` fails while seq 32 is still pending: batch stays pending and
    // unconfirmed so `demote_shm_to_heap` / `Drop` do NOT send `ShmDetach`, while preserving
    // the original `PutFailed` root cause.
    state.on_sync_result(false);
    assert!(state.is_in_flight());
    assert!(state.has_unconfirmed_in_flight());
    assert!(!state.can_detach());
    assert!(!state.is_available());
    assert_eq!(state.status(), ShmStatus::Disabled(DisableReason::PutFailed));
    assert!(state.needs_full_socket_repaint());

    // Only when the final request (seq 32) completes or errors does detach become safe.
    let mut completed_late = state;
    assert!(completed_late.on_completion(0x400, 32));
    assert!(!completed_late.is_in_flight());
    assert!(!completed_late.has_unconfirmed_in_flight());
    assert!(completed_late.can_detach());
    assert!(completed_late.needs_full_socket_repaint());

    // Abandoning the segment without detaching clears in-flight tracking while preserving
    // disabled status and the pending full socket repaint.
    state.on_segment_abandoned();
    assert!(!state.is_in_flight());
    assert!(!state.has_unconfirmed_in_flight());
    assert!(state.needs_full_socket_repaint());
}

#[test]
fn shmid_guard_retries_ipc_rmid_in_drop_only_after_failure() {
    use std::cell::Cell;

    let failed_then_ok_calls = Cell::new(0usize);
    {
        let mut guard = ShmidGuard::new(7, |_| {
            let n = failed_then_ok_calls.get() + 1;
            failed_then_ok_calls.set(n);
            n > 1
        });
        assert!(!guard.remove_now());
        assert_eq!(failed_then_ok_calls.get(), 1);
    }
    assert_eq!(failed_then_ok_calls.get(), 2);

    let immediate_ok_calls = Cell::new(0usize);
    {
        let mut guard = ShmidGuard::new(9, |_| {
            immediate_ok_calls.set(immediate_ok_calls.get() + 1);
            true
        });
        assert!(guard.remove_now());
        assert_eq!(immediate_ok_calls.get(), 1);
    }
    assert_eq!(immediate_ok_calls.get(), 1);
}

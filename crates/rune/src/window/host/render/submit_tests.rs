use std::cell::Cell;

use super::{
    FrameIdleWait, NativeViewEmptyCache, PRESENT_UNION_MAX_SMALL_WASTE_PX,
    coalesce_dx12_present_rects, should_commit_dirty_under_dcomp,
};

#[test]
fn coalesce_dx12_present_rects_collapses_low_waste_and_preserves_sparse_rects() {
    // Empty and single-rect lists already use <= 1 RECT.
    assert_eq!(coalesce_dx12_present_rects(&[]), None);
    assert_eq!(coalesce_dx12_present_rects(&[[0, 0, 100, 50]]), None);

    // Adjacent and overlapping rects with low true waste collapse into a single bounding rect.
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 100, 50], [100, 0, 200, 50]]),
        Some([0, 0, 200, 50]),
    );
    // Two overlapping 80x80 squares covering [10..130, 10..130]:
    // covered = 6400 + 6400 - 1600 = 11_200; union = 14_400; waste = 3_200 <= 4096.
    assert_eq!(
        coalesce_dx12_present_rects(&[[10, 10, 90, 90], [50, 50, 130, 130]]),
        Some([10, 10, 130, 130]),
    );

    // Duplicate/heavily overlapping rects plus a distant rect must use true covered area so
    // duplicate rects never understate union waste.
    // covered = 10_000 + 400 = 10_400; union = 48_400; waste = 38_000 (> 4096 and > 2_600).
    assert_eq!(
        coalesce_dx12_present_rects(&[
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [200, 200, 220, 220],
        ]),
        None,
    );

    // Small absolute waste (<= 4096 px^2) collapses even if relative overhead > 25%.
    assert_eq!(
        coalesce_dx12_present_rects(&[[10, 10, 30, 30], [40, 10, 60, 30]]),
        Some([10, 10, 60, 30]),
    );

    // Exact small-waste boundary: two 1x1 rects separated by PRESENT_UNION_MAX_SMALL_WASTE_PX px
    // in a 1-row strip (covered = 2, union = waste + 2).
    let max_gap = PRESENT_UNION_MAX_SMALL_WASTE_PX as i32;
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 1, 1], [1 + max_gap, 0, 2 + max_gap, 1]]),
        Some([0, 0, 2 + max_gap, 1]),
    );
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 1, 1], [2 + max_gap, 0, 3 + max_gap, 1]]),
        None,
    );

    // Large rects with <= 25% union overhead collapse cleanly.
    // covered = 400*200 + 400*200 = 160_000; union = 400*420 = 168_000; waste = 8_000 <= 40_000.
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 400, 200], [0, 220, 400, 420]]),
        Some([0, 0, 400, 420]),
    );

    // Widely separated rects (> 25% overhead AND > 4096 px^2 waste) stay separate.
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 100, 40], [1800, 1000, 1900, 1040]]),
        None,
    );

    // Degenerate rects are ignored; all-degenerate returns None.
    assert_eq!(coalesce_dx12_present_rects(&[[10, 10, 10, 50], [20, 20, 15, 30]]), None);
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 100, 50], [10, 10, 10, 20]]),
        Some([0, 0, 100, 50]),
    );

    // Extreme i32 coordinates never overflow width/height or area calculations.
    assert_eq!(
        coalesce_dx12_present_rects(&[[i32::MIN, 0, i32::MIN + 10, 10], [i32::MAX - 10, 0, i32::MAX, 10]]),
        None,
    );
}

#[test]
fn native_view_empty_cache_latches_only_after_sync_and_resyncs_on_transitions_or_swap() {
    let mut cache = NativeViewEmptyCache::new(4);

    // Querying without recording (e.g. missing HWND) must NOT latch empty state.
    assert!(cache.needs_sync((1u64, 0u64), true));
    assert!(cache.needs_sync((1, 0), true));

    // Once an empty sync completes cleanly, subsequent steady empty frames skip sync.
    cache.record_synced((1, 0), true);
    assert!(!cache.needs_sync((1, 0), true));
    assert!(!cache.needs_sync((1, 0), true));

    // Non-empty frame runs sync and clears the empty-synced latch once recorded.
    assert!(cache.needs_sync((1, 0), false));
    cache.record_synced((1, 0), false);
    assert!(cache.needs_sync((1, 0), false));

    // Transition back to empty runs sync ONCE to hide previously shown views, then skips.
    assert!(cache.needs_sync((1, 0), true));
    cache.record_synced((1, 0), true);
    assert!(!cache.needs_sync((1, 0), true));

    // New swap generation (resize / GPU rebind / CPU->GPU handover) runs sync once, then skips.
    assert!(cache.needs_sync((1, 1), true));
    cache.record_synced((1, 1), true);
    assert!(!cache.needs_sync((1, 1), true));

    // Bounded eviction prevents unbounded growth across closed windows.
    for w in 2..=6 {
        assert!(cache.needs_sync((w, 0), true));
        cache.record_synced((w, 0), true);
        assert!(!cache.needs_sync((w, 0), true));
    }
    // Evicted oldest key (1, 0) safely re-syncs once rather than leaking or skipping stale state.
    assert!(cache.needs_sync((1, 0), true));
    cache.record_synced((1, 0), true);
    assert!(!cache.needs_sync((1, 0), true));
}

#[test]
fn dirty_under_dcomp_skips_polling_when_unchanged_rebinding_or_without_handover() {
    let calls = Cell::new(0u32);
    let run = |pending: &mut Option<u64>, dirty: bool, rebinding: bool, hgen: Option<u64>| {
        should_commit_dirty_under_dcomp(pending, dirty, rebinding, hgen, || {
            calls.set(calls.get() + 1);
            true
        })
    };

    let mut pending = None;
    assert!(!run(&mut pending, false, false, Some(7)), "unchanged plan must not poll or commit");
    assert_eq!(pending, None);
    assert!(!run(&mut pending, true, true, Some(7)), "active Rebinding owns its full-idle commit gate");
    assert_eq!(pending, Some(7), "Rebinding preserves pending commit until handover commits or clears");
    assert!(!run(&mut pending, true, false, None), "hosts without a handover cannot commit");
    assert_eq!(pending, None, "dropping handover clears stale pending commit");
    assert!(!run(&mut pending, false, true, None));
    assert_eq!(calls.get(), 0, "skipped preconditions must invoke zero submission waits");
}

#[test]
fn dirty_under_dcomp_preserves_pending_commit_and_retries_on_identical_next_frame() {
    let mut pending = None;
    let polls = Cell::new(0u32);

    // Frame 1: dirty visual update, but submission wait fails -> commit suppressed, pending kept.
    assert!(!should_commit_dirty_under_dcomp(&mut pending, true, false, Some(42), || {
        polls.set(polls.get() + 1);
        false
    }));
    assert_eq!(pending, Some(42), "suppressed commit must retain pending state for next frame");
    assert_eq!(polls.get(), 1);

    // Frame 2: identical visual plan (`sync_dirty == false`) retries and commits once live.
    assert!(should_commit_dirty_under_dcomp(&mut pending, false, false, Some(42), || {
        polls.set(polls.get() + 1);
        true
    }));
    assert_eq!(pending, None, "successful commit clears pending state");
    assert_eq!(polls.get(), 2);

    // Frame 3: steady identical frame after commit performs zero polls.
    assert!(!should_commit_dirty_under_dcomp(&mut pending, false, false, Some(42), || {
        polls.set(polls.get() + 1);
        true
    }));
    assert_eq!(polls.get(), 2, "clean frame after commit must not poll again");

    // Rotating to a new handover generation drops stale pending state from the old generation.
    assert!(!should_commit_dirty_under_dcomp(&mut pending, true, false, Some(42), || false));
    assert_eq!(pending, Some(42));
    assert!(!should_commit_dirty_under_dcomp(&mut pending, false, false, Some(43), || {
        polls.set(polls.get() + 1);
        true
    }));
    assert_eq!(pending, None, "handover generation change must discard stale pending commit");
    assert_eq!(polls.get(), 2);
}

#[test]
fn dirty_under_dcomp_waits_once_and_commits_only_when_submission_finishes_live() {
    // Healthy submission on a live device commits once and memoizes repeated checks.
    let mut ok_wait = FrameIdleWait::default();
    let polls = Cell::new(0u32);
    let mut commit = |lost: bool| {
        let mut pending = None;
        should_commit_dirty_under_dcomp(&mut pending, true, false, Some(1), || {
            ok_wait.wait_submission_live(
                || {
                    polls.set(polls.get() + 1);
                    Ok(rune_gpu::PollStatus::WaitSucceeded)
                },
                || lost,
            )
        })
    };
    assert!(commit(false), "dirty steady-state Under plan commits once submission completes");
    assert!(commit(false), "repeated check in same frame reuses memoized submission wait");
    assert_eq!(polls.get(), 1, "targeted submission wait must poll at most once per frame");
    assert!(!commit(true), "post-poll device loss must suppress DirectComposition commit");
    assert_eq!(polls.get(), 1, "post-poll loss must not trigger another poll");

    // Failed submission poll suppresses commit and does not re-poll.
    let mut err_wait = FrameIdleWait::default();
    let err_polls = Cell::new(0u32);
    let mut err_pending = None;
    for _ in 0..2 {
        assert!(!should_commit_dirty_under_dcomp(&mut err_pending, true, false, Some(1), || {
            err_wait.wait_submission_live(
                || {
                    err_polls.set(err_polls.get() + 1);
                    Err(rune_gpu::health::PollFailed::Lost)
                },
                || false,
            )
        }));
    }
    assert_eq!(err_pending, Some(1));
    assert_eq!(err_polls.get(), 1, "failed submission wait must not re-poll in the same frame");
}

#[test]
fn frame_idle_wait_cross_memoizes_full_device_and_submission_waits() {
    // 1. Prior wait_live(Ok) satisfies wait_submission_live with 0 extra polls and still checks is_lost().
    let mut after_live_ok = FrameIdleWait::default();
    let live_polls = Cell::new(0u32);
    let sub_polls = Cell::new(0u32);
    assert!(after_live_ok.wait_live(
        || {
            live_polls.set(live_polls.get() + 1);
            Ok(rune_gpu::PollStatus::QueueEmpty)
        },
        || false,
    ));
    assert!(after_live_ok.wait_submission_live(
        || {
            sub_polls.set(sub_polls.get() + 1);
            Ok(rune_gpu::PollStatus::WaitSucceeded)
        },
        || false,
    ));
    assert!(
        !after_live_ok.wait_submission_live(
            || {
                sub_polls.set(sub_polls.get() + 1);
                Ok(rune_gpu::PollStatus::WaitSucceeded)
            },
            || true,
        ),
        "reused wait_live result must still respect post-poll device loss",
    );
    assert_eq!(live_polls.get(), 1);
    assert_eq!(sub_polls.get(), 0, "wait_live already drained the device, so submission wait must not poll");

    // 2. Prior wait_live(Err) short-circuits wait_submission_live with 0 extra polls.
    let mut after_live_err = FrameIdleWait::default();
    let sub_after_err = Cell::new(0u32);
    assert!(!after_live_err.wait_live(|| Err(rune_gpu::health::PollFailed::Lost), || false));
    assert!(!after_live_err.wait_submission_live(
        || {
            sub_after_err.set(sub_after_err.get() + 1);
            Ok(rune_gpu::PollStatus::WaitSucceeded)
        },
        || false,
    ));
    assert_eq!(sub_after_err.get(), 0);

    // 3. Prior wait_submission_live(Ok) still lets wait_live run its full-device drain once.
    let mut sub_then_live = FrameIdleWait::default();
    let s_polls = Cell::new(0u32);
    let l_polls = Cell::new(0u32);
    assert!(sub_then_live.wait_submission_live(
        || {
            s_polls.set(s_polls.get() + 1);
            Ok(rune_gpu::PollStatus::WaitSucceeded)
        },
        || false,
    ));
    assert!(sub_then_live.wait_live(
        || {
            l_polls.set(l_polls.get() + 1);
            Ok(rune_gpu::PollStatus::QueueEmpty)
        },
        || false,
    ));
    assert!(sub_then_live.wait_live(
        || {
            l_polls.set(l_polls.get() + 1);
            Ok(rune_gpu::PollStatus::QueueEmpty)
        },
        || false,
    ));
    assert_eq!(s_polls.get(), 1);
    assert_eq!(l_polls.get(), 1, "wait_live after targeted wait_submission_live polls full idle once");

    // 4. Prior wait_submission_live(Err) latches wait_live failure with 0 second poll.
    let mut sub_err_then_live = FrameIdleWait::default();
    let se_polls = Cell::new(0u32);
    let le_polls = Cell::new(0u32);
    assert!(!sub_err_then_live.wait_submission_live(
        || {
            se_polls.set(se_polls.get() + 1);
            Err(rune_gpu::health::PollFailed::Lost)
        },
        || false,
    ));
    assert!(!sub_err_then_live.wait_live(
        || {
            le_polls.set(le_polls.get() + 1);
            Ok(rune_gpu::PollStatus::QueueEmpty)
        },
        || false,
    ));
    assert_eq!(se_polls.get(), 1);
    assert_eq!(le_polls.get(), 0, "failed submission poll must short-circuit later wait_live without re-polling");

    // 5. Successful narrow submission poll followed by device loss latches loss so a later
    //    wait_live never invokes a full-device poll on the lost device.
    let mut sub_ok_then_lost = FrameIdleWait::default();
    let lost_sub_polls = Cell::new(0u32);
    let lost_live_polls = Cell::new(0u32);
    assert!(!sub_ok_then_lost.wait_submission_live(
        || {
            lost_sub_polls.set(lost_sub_polls.get() + 1);
            Ok(rune_gpu::PollStatus::WaitSucceeded)
        },
        || true,
    ));
    assert!(!sub_ok_then_lost.wait_live(
        || {
            lost_live_polls.set(lost_live_polls.get() + 1);
            Ok(rune_gpu::PollStatus::QueueEmpty)
        },
        || false,
    ));
    assert_eq!(lost_sub_polls.get(), 1);
    assert_eq!(
        lost_live_polls.get(),
        0,
        "device loss observed after wait_submission_live must latch and skip subsequent wait_live polls",
    );
}

#[test]
fn dirty_under_dcomp_waits_for_live_wgpu_submission_index() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let gpu = crate::render::Gpu::try_for_display(
        crate::render::Gpu::wgpu_instance(),
        rune_gpu::Features::empty(),
    )
    .expect("display wgpu device");

    let enc1 = gpu
        .device
        .create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("under-dcomp-sub1") });
    let sub1 = gpu.queue.submit([enc1.finish()]);
    let enc2 = gpu
        .device
        .create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("under-dcomp-sub2") });
    let _sub2 = gpu.queue.submit([enc2.finish()]);

    let mut wait = FrameIdleWait::default();
    let mut pending = None;
    let polls = Cell::new(0u32);
    assert!(should_commit_dirty_under_dcomp(&mut pending, true, false, Some(9), || {
        wait.wait_submission_live(
            || {
                polls.set(polls.get() + 1);
                rune_gpu::health::poll(
                    &gpu.device,
                    rune_gpu::PollType::Wait {
                        submission_index: Some(sub1.clone()),
                        timeout: None,
                    },
                )
            },
            || gpu.is_lost(),
        )
    }));
    assert_eq!(pending, None);
    assert_eq!(polls.get(), 1);

    // Full-device wait after the targeted submission wait drains the remaining queue cleanly.
    assert!(wait.wait_live(
        || rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()),
        || gpu.is_lost(),
    ));
}

//! Unit tests for [`super::PresentSignalMode`], [`super::batch_ends_in_present`], and
//! [`super::plan_target_sem_ops`].

use super::{
    CbImageState, PresentSignalMode, TargetSemOps, batch_ends_in_present, plan_target_sem_ops,
    should_signal_present,
};

#[test]
fn batch_ends_in_present_tracks_submission_order_and_fails_closed() {
    use CbImageState::{Other, PresentReady, Untouched};

    assert!(!batch_ends_in_present([]));
    assert!(!batch_ends_in_present([Untouched, Untouched]));
    assert!(!batch_ends_in_present([Other]));
    assert!(batch_ends_in_present([PresentReady]));
    assert!(batch_ends_in_present([Other, PresentReady]));
    // Trailing unrelated command buffer (e.g. external dmabuf release barrier) preserves readiness.
    assert!(batch_ends_in_present([Untouched, PresentReady, Untouched]));
    // A later command buffer touching the image again (or issuing raw Vulkan commands) clears it.
    assert!(!batch_ends_in_present([PresentReady, Other]));
    assert!(!batch_ends_in_present([PresentReady, Untouched, Other]));
    // Re-transitioning back to `PRESENT_SRC_KHR` at the end restores readiness.
    assert!(batch_ends_in_present([PresentReady, Other, PresentReady]));
}

#[test]
fn should_signal_present_respects_mode() {
    assert!(!should_signal_present(PresentSignalMode::Never, false));
    assert!(!should_signal_present(PresentSignalMode::Never, true));
    assert!(!should_signal_present(PresentSignalMode::WhenReady, false));
    assert!(should_signal_present(PresentSignalMode::WhenReady, true));
    assert!(should_signal_present(PresentSignalMode::Always, false));
    assert!(should_signal_present(PresentSignalMode::Always, true));
}

#[test]
fn plan_target_sem_ops_covers_single_multi_and_followup_submits() {
    // First submit ending in `PRESENT_SRC_KHR`: wait acquire, signal present in one submit.
    assert_eq!(
        plan_target_sem_ops(false, false, false, true),
        TargetSemOps { wait_acquire: true, wait_present: false, signal_present: true }
    );
    // First submit without present transition: wait acquire only; `present()` handles the rest.
    assert_eq!(
        plan_target_sem_ops(false, false, false, false),
        TargetSemOps { wait_acquire: true, wait_present: false, signal_present: false }
    );
    // Second submit finishing a multi-submit frame in `PRESENT_SRC_KHR`: signal present only.
    assert_eq!(
        plan_target_sem_ops(true, false, false, true),
        TargetSemOps { wait_acquire: false, wait_present: false, signal_present: true }
    );
    // Follow-up submit drawing (or `write_texture`) after an earlier present-ready submit:
    // consume the signaled present semaphore without re-signaling so `present()` re-transitions.
    assert_eq!(
        plan_target_sem_ops(true, true, false, false),
        TargetSemOps { wait_acquire: false, wait_present: true, signal_present: false }
    );
    // Double-submit both signaling present: wait on prior present semaphore before re-signaling.
    assert_eq!(
        plan_target_sem_ops(true, true, false, true),
        TargetSemOps { wait_acquire: false, wait_present: true, signal_present: true }
    );
    // Already-presented frame never waits on the present semaphore again.
    assert_eq!(
        plan_target_sem_ops(true, true, true, false),
        TargetSemOps { wait_acquire: false, wait_present: false, signal_present: false }
    );
}

#[test]
fn multi_surface_batch_decides_each_target_independently() {
    use CbImageState::{Other, PresentReady, Untouched};

    let surface_a = [PresentReady, Untouched];
    let surface_b = [Untouched, Other];
    let sig_a = should_signal_present(PresentSignalMode::WhenReady, batch_ends_in_present(surface_a));
    let sig_b = should_signal_present(PresentSignalMode::WhenReady, batch_ends_in_present(surface_b));
    assert!(sig_a);
    assert!(!sig_b);
    assert_eq!(
        plan_target_sem_ops(false, false, false, sig_a),
        TargetSemOps { wait_acquire: true, wait_present: false, signal_present: true }
    );
    assert_eq!(
        plan_target_sem_ops(false, false, false, sig_b),
        TargetSemOps { wait_acquire: true, wait_present: false, signal_present: false }
    );
}

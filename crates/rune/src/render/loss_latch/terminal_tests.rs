use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::TerminalLoss;
use crate::render::loss_latch::{GpuFailureKind, GpuLossLatch, GpuLossPolicy};

fn counter() -> (Arc<AtomicUsize>, impl Fn(&str) + Send + Sync + 'static) {
    let count = Arc::new(AtomicUsize::new(0));
    let hook = Arc::clone(&count);
    (count, move |_: &str| { hook.fetch_add(1, Ordering::SeqCst); })
}

#[test]
fn recover_has_no_latch_and_every_guard_reads_healthy() {
    let mut tl = TerminalLoss::new(GpuLossPolicy::Recover, Some(GpuLossLatch::new()));
    assert!(!tl.is_terminal());
    assert!(tl.latch().is_none(), "Recover ignores a latch it is handed");
    assert!(!tl.is_failed());
    assert!(!tl.sample(None));
    tl.record(None, GpuFailureKind::SurfaceFailed, "ignored");
    assert!(!tl.is_failed());
    let (wakes, hook) = counter();
    tl.connect_wake(hook);
    tl.prepare_clean_gpu_drop(None);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn dropping_terminal_loss_unregisters_its_wake_hook_and_reconnecting_replaces_it() {
    let latch = GpuLossLatch::new();
    let (wakes, hook) = counter();
    {
        let mut tl = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
        tl.connect_wake(hook);
        assert_eq!(latch.wake_count(), 1);
        let (_, again) = counter();
        tl.connect_wake(again);
        assert_eq!(latch.wake_count(), 1, "reconnecting replaces rather than duplicates the hook");
    }
    assert_eq!(latch.wake_count(), 0, "dropping TerminalLoss must unregister its wake hook");
    assert!(latch.record_device_lost(false, "lost after the host went"));
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "a dropped host's wake hook must not fire");
}

#[test]
fn set_latch_follows_the_app_latch_and_drops_the_old_hook() {
    let latch = GpuLossLatch::new();
    let mut tl = TerminalLoss::new(GpuLossPolicy::Recover, None);
    tl.set_latch(Some(Arc::clone(&latch)));
    assert!(tl.is_terminal());
    let (_, hook) = counter();
    tl.connect_wake(hook);
    assert_eq!(latch.wake_count(), 1);
    tl.set_latch(None);
    assert!(!tl.is_terminal());
    assert_eq!(latch.wake_count(), 0, "switching latches unregisters the hook on the old one");
}

#[test]
fn clean_drop_without_a_gpu_detaches_a_healthy_latch_and_keeps_a_failed_one() {
    // A host that drops with no device (closed, parked, never shown) still detaches, so the next
    // drop-triggered `Destroyed` never falsely latches; attaching a device re-arms it.
    let latch = GpuLossLatch::new();
    let tl = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    tl.prepare_clean_gpu_drop(None);
    assert!(!latch.record_device_lost(true, "drop-triggered Destroyed"), "detached latch ignores Destroyed");
    assert!(!latch.is_failed());

    let failed = GpuLossLatch::new();
    assert!(failed.record_failure(GpuFailureKind::UncapturedError, "first"));
    TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&failed))).prepare_clean_gpu_drop(None);
    assert_eq!(failed.reason().as_deref(), Some("first"), "a failed latch keeps its first reason");
}

#[test]
fn frame_teardown_waits_for_a_live_texture_and_enter_runs_once() {
    let mut tl = TerminalLoss::new(GpuLossPolicy::Terminal, None);
    // Off-frame: a loss tears down now.
    assert!(tl.loss_noticed());
    // In-frame: the teardown waits until the frame's texture is presented or dropped.
    tl.note_frame_texture_acquired_direct();
    assert!(tl.has_live_texture());
    assert!(!tl.loss_noticed());
    assert!(!tl.loss_noticed(), "repeated notices still wait");
    assert!(tl.texture_released());
    assert!(!tl.has_live_texture());
    // A healthy frame releases with nothing owed.
    tl.note_frame_texture_acquired_direct();
    assert!(!tl.texture_released());

    assert!(!tl.entered());
    assert!(!tl.enter(), "the first teardown runs");
    assert!(tl.enter(), "a second one sees it already ran");
    assert!(tl.entered());
}

#[test]
fn record_keeps_the_first_reason_and_a_host_s_lost_reason_names_it() {
    let tl = TerminalLoss::new(GpuLossPolicy::Terminal, None).lost_reason("its GPU device was lost");
    tl.record(None, GpuFailureKind::SurfaceFailed, "could not resize its GPU surface");
    tl.record(None, GpuFailureKind::DeviceLost, "second");
    assert_eq!(tl.reason().as_deref(), Some("could not resize its GPU surface"));
    assert!(tl.sample(None));
}

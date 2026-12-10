use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{MetalSlotWake, PendingSlotRetry};

#[test]
fn metal_slot_wake_coalesces_completions_and_ignores_stale_after_replace_or_drop() {
    let t0 = crate::time::now();
    let sent = Arc::new(AtomicUsize::new(0));
    let sent_cb = Arc::clone(&sent);
    let mut wake = MetalSlotWake::new(Arc::new(move || {
        sent_cb.fetch_add(1, Ordering::Relaxed);
    }));

    // Bind surface generation 1 and arm a contended slot retry.
    let cb1 = wake.bind();
    assert_eq!(wake.generation(), 1);
    let target1 = t0 + Duration::from_millis(16);
    wake.note_slot_busy(Some(target1), false);
    assert!(wake.is_waiting());

    // Multiple off-thread completion signals coalesce into a single WakeEvent::FrameSlot.
    cb1();
    cb1();
    cb1();
    assert_eq!(sent.load(Ordering::Relaxed), 1, "completions must coalesce to one wake");

    // Main thread consumes the wake once and receives the exact generation-scoped retry.
    assert_eq!(
        wake.take_wake(),
        Some(PendingSlotRetry { target: Some(target1), urgent: false, generation: 1 })
    );
    assert!(!wake.is_waiting());
    assert_eq!(wake.take_wake(), None, "second wake must not duplicate submission");

    // Already-signaled completion arriving before `note_slot_busy` still wakes cleanly once
    // `note_slot_busy` finishes on the main thread.
    cb1();
    assert_eq!(sent.load(Ordering::Relaxed), 2);
    let target2 = t0 + Duration::from_millis(33);
    wake.note_slot_busy(Some(target2), true);
    assert_eq!(
        wake.take_wake(),
        Some(PendingSlotRetry { target: Some(target2), urgent: true, generation: 1 })
    );

    // Fallback display-link tick succeeds first (`note_acquired`): queued wake becomes a no-op.
    wake.note_slot_busy(Some(target2), false);
    cb1();
    assert_eq!(sent.load(Ordering::Relaxed), 3);
    wake.note_acquired();
    assert_eq!(wake.take_wake(), None, "satisfied retry must not trigger duplicate redraw");

    // Surface reconfigure / replace bumps generation: old callback `cb1` is completely ignored.
    let cb2 = wake.bind();
    assert_eq!(wake.generation(), 2);
    wake.note_slot_busy(Some(target2), false);
    cb1();
    assert_eq!(sent.load(Ordering::Relaxed), 3, "stale callback from replaced surface must be ignored");
    cb2();
    assert_eq!(sent.load(Ordering::Relaxed), 4, "live generation callback fires once");
    assert_eq!(
        wake.take_wake(),
        Some(PendingSlotRetry { target: Some(target2), urgent: false, generation: 2 })
    );

    // Hard stop (`clear_retry`) discards pending retry without bumping generation.
    wake.note_slot_busy(Some(target2), false);
    wake.clear_retry();
    assert!(!wake.is_waiting());
    assert_eq!(wake.take_wake(), None);

    // Detach / drop invalidates generation so late off-thread completions never fire.
    wake.note_slot_busy(Some(target2), false);
    wake.detach();
    assert_eq!(wake.generation(), 0);
    assert!(!wake.is_waiting());
    cb2();
    assert_eq!(sent.load(Ordering::Relaxed), 4, "detached callback must not fire");

    let cb3 = wake.bind();
    drop(wake);
    cb3();
    assert_eq!(sent.load(Ordering::Relaxed), 4, "dropped wake controller must ignore callbacks");
}

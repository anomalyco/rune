use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{MetalSlotWake, PendingSlotRetry};
use crate::window::host::events::note_validated_macos_slot_wake;
use crate::window::surface::{LoopFrame, TimerFrame};

fn new_wake_with_queue() -> (MetalSlotWake, Arc<Mutex<Vec<u64>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_cb = Arc::clone(&sent);
    let wake = MetalSlotWake::new(Arc::new(move |ticket| {
        crate::sync::lock_unpoisoned(&sent_cb).push(ticket);
    }));
    (wake, sent)
}

#[test]
fn metal_slot_wake_coalesces_completions_and_ignores_stale_after_replace_or_drop() {
    let t0 = crate::time::now();
    let (mut wake, sent) = new_wake_with_queue();

    // Bind surface generation 1 and arm a contended slot retry.
    let cb1 = wake.bind();
    assert_eq!(wake.generation(), 1);
    let t1 = wake.ticket();
    assert_ne!(t1, 0);
    let target1 = t0 + Duration::from_millis(16);
    let armed1 = cb1.arm();
    wake.note_slot_busy(Some(target1), false);
    assert!(wake.is_waiting());

    // Multiple off-thread completion signals coalesce into a single WakeEvent::FrameSlot.
    armed1.fire();
    armed1.fire();
    armed1.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![t1], "completions must coalesce to one wake");

    // Main thread consumes the wake once and receives the exact generation/ticket-scoped retry.
    assert_eq!(
        wake.take_wake(t1),
        Some(PendingSlotRetry { target: Some(target1), urgent: false, generation: 1, ticket: t1 })
    );
    assert!(!wake.is_waiting());
    assert_eq!(wake.take_wake(t1), None, "duplicate ticket must not trigger second submission");

    // Already-signaled completion arriving before `note_slot_busy` still wakes cleanly once
    // `note_slot_busy` finishes on the main thread.
    let t2 = wake.ticket();
    assert!(t2 > t1);
    cb1.arm().fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![t1, t2]);
    let target2 = t0 + Duration::from_millis(33);
    wake.note_slot_busy(Some(target2), true);
    assert_eq!(
        wake.take_wake(t2),
        Some(PendingSlotRetry { target: Some(target2), urgent: true, generation: 1, ticket: t2 })
    );

    // Fallback display-link tick succeeds first (`note_acquired`): queued wake becomes a no-op
    // and cannot steal a subsequent retry on the same surface generation.
    let t3 = wake.ticket();
    let armed3 = cb1.arm();
    wake.note_slot_busy(Some(target2), false);
    armed3.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![t1, t2, t3]);
    wake.note_acquired();
    let t4 = wake.ticket();
    assert!(t4 > t3);
    let armed4 = cb1.arm();
    wake.note_slot_busy(Some(target2), true);
    assert_eq!(
        wake.take_wake(t3),
        None,
        "stale wake from before note_acquired must not consume newer retry"
    );
    assert!(wake.is_waiting(), "newer retry must remain intact after stale wake");
    armed4.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![t1, t2, t3, t4]);
    assert_eq!(
        wake.take_wake(t4),
        Some(PendingSlotRetry { target: Some(target2), urgent: true, generation: 1, ticket: t4 })
    );

    // Surface reconfigure / replace bumps generation: old callback `cb1` (both pre-armed and
    // newly armed) is completely ignored.
    let armed_before_replace = cb1.arm();
    let cb2 = wake.bind();
    assert_eq!(wake.generation(), 2);
    let t5 = wake.ticket();
    assert!(t5 > t4);
    let armed5 = cb2.arm();
    wake.note_slot_busy(Some(target2), false);
    armed_before_replace.fire();
    cb1.arm().fire();
    assert_eq!(crate::sync::lock_unpoisoned(&sent).len(), 4, "stale callback from replaced surface must be ignored");
    armed5.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![t1, t2, t3, t4, t5], "live generation callback fires once");
    assert_eq!(
        wake.take_wake(t5),
        Some(PendingSlotRetry { target: Some(target2), urgent: false, generation: 2, ticket: t5 })
    );

    // Hard stop (`clear_retry`) discards pending retry and invalidates its ticket.
    let t6 = wake.ticket();
    let armed6 = cb2.arm();
    wake.note_slot_busy(Some(target2), false);
    armed6.fire();
    wake.clear_retry();
    assert!(!wake.is_waiting());
    assert_eq!(wake.take_wake(t6), None, "queued wake from before hard stop must be ignored");

    // Detach / drop invalidates generation so late off-thread completions never fire.
    let sent_before_detach = crate::sync::lock_unpoisoned(&sent).len();
    let armed_before_detach = cb2.arm();
    wake.note_slot_busy(Some(target2), false);
    wake.detach();
    assert_eq!(wake.generation(), 0);
    assert_eq!(wake.ticket(), 0);
    assert!(!wake.is_waiting());
    armed_before_detach.fire();
    cb2.arm().fire();
    assert_eq!(crate::sync::lock_unpoisoned(&sent).len(), sent_before_detach, "detached callback must not fire");

    let cb3 = wake.bind();
    assert_eq!(wake.generation(), 3, "rebind after detach must advance generation monotonically");
    let armed_before_drop = cb3.arm();
    drop(wake);
    armed_before_drop.fire();
    cb3.arm().fire();
    assert_eq!(
        crate::sync::lock_unpoisoned(&sent).len(),
        sent_before_detach,
        "dropped wake controller must ignore callbacks"
    );
}

#[test]
fn completion_a_leaving_waiter_before_fallback_acquire_and_b_arm_cannot_consume_b() {
    let t0 = crate::time::now();
    let (mut wake, sent) = new_wake_with_queue();

    // Same surface generation: arm retry A on ticket_a; completion A leaves PaceWaiter before
    // executing its callback.
    let binding = wake.bind();
    let generation = wake.generation();
    let ticket_a = wake.ticket();
    let armed_a = binding.arm();
    wake.note_slot_busy(Some(t0 + Duration::from_millis(16)), false);

    // Before A's callback executes, a fallback acquire succeeds (advancing the ticket to
    // ticket_b) and a subsequent contended acquire arms retry B on the same surface.
    wake.note_acquired();
    let ticket_b = wake.ticket();
    assert!(ticket_b > ticket_a);
    let target_b = t0 + Duration::from_millis(33);
    let armed_b = binding.arm();
    wake.note_slot_busy(Some(target_b), true);

    // Now A's delayed callback executes: because its ticket was captured at arm time, it can
    // never read ticket_b, enqueue a wake for B, or poison B's latch.
    armed_a.fire();
    assert!(
        crate::sync::lock_unpoisoned(&sent).is_empty(),
        "delayed completion A must never post B's ticket"
    );
    assert_eq!(wake.take_wake(ticket_a), None);
    assert!(wake.is_waiting(), "retry B must remain armed after delayed completion A");
    assert_eq!(wake.ticket(), ticket_b);

    // B's own completion fires cleanly and consumes retry B once.
    armed_b.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![ticket_b]);
    assert_eq!(
        wake.take_wake(ticket_b),
        Some(PendingSlotRetry { target: Some(target_b), urgent: true, generation, ticket: ticket_b })
    );
    assert!(!wake.is_waiting());
}

#[test]
fn enqueue_a_then_bind_and_arm_b_then_deliver_a_preserves_b_retry_and_latch() {
    let t0 = crate::time::now();
    let (mut wake, sent) = new_wake_with_queue();

    // Generation A binds, arms retry A, and enqueues WakeEvent::FrameSlot(_, ticket_a).
    let cb_a = wake.bind();
    let gen_a = wake.generation();
    let ticket_a = wake.ticket();
    let target_a = t0 + Duration::from_millis(16);
    let armed_a = cb_a.arm();
    wake.note_slot_busy(Some(target_a), false);
    armed_a.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![ticket_a]);

    // Before ticket_a is delivered on the main thread, generation B binds and arms retry B.
    let cb_b = wake.bind();
    let gen_b = wake.generation();
    let ticket_b = wake.ticket();
    assert!(gen_b > gen_a);
    assert!(ticket_b > ticket_a);
    let target_b = t0 + Duration::from_millis(33);
    let armed_b = cb_b.arm();
    wake.note_slot_busy(Some(target_b), true);

    // Delivering older generation-A wake MUST be a pure no-op: B's retry and latch stay intact.
    assert_eq!(wake.take_wake(ticket_a), None, "stale wake A must be ignored");
    assert!(wake.is_waiting(), "stale wake A must not consume B's armed retry");
    assert_eq!(wake.generation(), gen_b);
    assert_eq!(wake.ticket(), ticket_b);

    // Even if cb_b already signaled before stale wake A was delivered, A cannot poison B's latch.
    armed_b.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![ticket_a, ticket_b]);
    assert_eq!(wake.take_wake(ticket_a), None);
    armed_b.fire();
    assert_eq!(
        *crate::sync::lock_unpoisoned(&sent),
        vec![ticket_a, ticket_b],
        "stale wake A must not clear B's coalescing latch"
    );

    // Delivering B's own wake consumes B's retry cleanly.
    assert_eq!(
        wake.take_wake(ticket_b),
        Some(PendingSlotRetry { target: Some(target_b), urgent: true, generation: gen_b, ticket: ticket_b })
    );
    assert!(!wake.is_waiting());
}

#[test]
fn detach_then_rebind_never_reuses_generation_or_ticket_and_ignores_old_callback() {
    let t0 = crate::time::now();
    let (mut wake, sent) = new_wake_with_queue();

    let cb_a = wake.bind();
    let gen_a = wake.generation();
    let ticket_a = wake.ticket();
    assert_eq!(gen_a, 1);
    let armed_a = cb_a.arm();

    // Detach clears live generation/ticket without resetting monotonic counters.
    wake.detach();
    assert_eq!(wake.generation(), 0);
    assert_eq!(wake.ticket(), 0);

    // Rebinding allocates strictly higher generation and ticket (never reusing A).
    let cb_b = wake.bind();
    let gen_b = wake.generation();
    let ticket_b = wake.ticket();
    assert!(gen_b > gen_a, "generation must never be reused after detach");
    assert!(ticket_b > ticket_a, "ticket must never be reused after detach");

    let target_b = t0 + Duration::from_millis(16);
    let armed_b = cb_b.arm();
    wake.note_slot_busy(Some(target_b), false);

    // Invoking A's callback after detach -> rebind must be ignored and must not send or poison B.
    armed_a.fire();
    cb_a.arm().fire();
    assert!(crate::sync::lock_unpoisoned(&sent).is_empty(), "pre-detach callback A must be ignored after rebind");
    assert_eq!(wake.take_wake(ticket_a), None, "pre-detach ticket A must be ignored after rebind");
    assert!(wake.is_waiting());

    // Live callback B still wakes and consumes B's retry once.
    armed_b.fire();
    assert_eq!(*crate::sync::lock_unpoisoned(&sent), vec![ticket_b]);
    assert_eq!(
        wake.take_wake(ticket_b),
        Some(PendingSlotRetry { target: Some(target_b), urgent: false, generation: gen_b, ticket: ticket_b })
    );
}

#[test]
fn stale_macos_slot_wake_preserves_quiet_and_loop_frame_while_validated_clears_quiet_only() {
    let t0 = crate::time::now();
    let (mut wake, _sent) = new_wake_with_queue();
    let cb = wake.bind();
    let ticket = wake.ticket();
    let armed = cb.arm();
    wake.note_slot_busy(Some(t0 + Duration::from_millis(16)), false);
    armed.fire();

    let mut timer = TimerFrame::default();
    let mut loops = LoopFrame::default();
    timer.asked_quiet(t0);

    // Stale ticket: `take_wake` returns None before pacing flags are touched -> both stay intact.
    if wake.take_wake(ticket + 99).is_some() {
        note_validated_macos_slot_wake(&mut timer);
    }
    assert!(timer.quiet(), "stale macOS FrameSlot wake must preserve quiet timer");
    assert!(loops.only_loops(), "stale macOS FrameSlot wake must leave LoopFrame untouched");

    // Validated retry: marks non-quiet before redraw while keeping LoopFrame untouched.
    assert!(wake.take_wake(ticket).is_some());
    note_validated_macos_slot_wake(&mut timer);
    assert!(!timer.take_quiet(), "validated macOS slot retry must draw non-quiet");
    assert!(loops.only_loops(), "validated macOS slot retry must keep LoopFrame untouched");
}

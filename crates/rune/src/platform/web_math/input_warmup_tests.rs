use std::sync::{Arc, atomic::Ordering};

use super::*;

fn fresh_shared() -> Arc<SharedCore> {
    Arc::new(SharedCore::default())
}

fn collect(effects: Effects<Effect>) -> Vec<Effect> {
    effects.into_iter().collect()
}

#[test]
fn single_bridge_runs_three_stages_then_drops_scratch_and_marks_warmed() {
    let mut m = InputWarmup::default();
    assert_eq!(m.state(), State::Cold);

    let w1 = m.alloc_waiter();
    let s1 = fresh_shared();
    let eff = collect(m.step(Event::Presented { waiter: w1, shared: s1 }));
    let [Effect::ScheduleIdle { attempt: a1 }] = eff.as_slice() else {
        panic!("expected ScheduleIdle, got {eff:?}");
    };
    assert_eq!(m.state(), State::Scheduled { attempt: *a1, stage: WarmupStage::TouchDownAndHit });
    assert_eq!(m.waiter_count(), 1);

    // Stage 1 -> schedules Stage 2
    let eff = collect(m.step(Event::IdleDue { attempt: *a1 }));
    assert_eq!(eff.len(), 2);
    assert_eq!(eff[0], Effect::RunStage(WarmupStage::TouchDownAndHit));
    let Effect::ScheduleIdle { attempt: a2 } = eff[1] else {
        panic!("expected ScheduleIdle for stage 2, got {eff:?}");
    };
    assert_ne!(a2, *a1);
    assert_eq!(m.state(), State::Scheduled { attempt: a2, stage: WarmupStage::TouchReleaseAndSelection });

    // Stage 2 -> schedules Stage 3
    let eff = collect(m.step(Event::IdleDue { attempt: a2 }));
    assert_eq!(eff.len(), 2);
    assert_eq!(eff[0], Effect::RunStage(WarmupStage::TouchReleaseAndSelection));
    let Effect::ScheduleIdle { attempt: a3 } = eff[1] else {
        panic!("expected ScheduleIdle for stage 3, got {eff:?}");
    };
    assert_eq!(m.state(), State::Scheduled { attempt: a3, stage: WarmupStage::ScrollAndDesktopPointer });

    // Stage 3 -> drops scratch, emits web.input.warmed mark, clears waiters, transitions to Warmed
    let eff = collect(m.step(Event::IdleDue { attempt: a3 }));
    assert_eq!(
        eff,
        vec![
            Effect::RunStage(WarmupStage::ScrollAndDesktopPointer),
            Effect::DropScratch,
            Effect::MarkWarmed,
        ]
    );
    assert_eq!(m.state(), State::Warmed);
    assert_eq!(m.waiter_count(), 0);

    // Further presented bridges or unregisters after Warmed are no-ops and retain zero waiters.
    let w2 = m.alloc_waiter();
    let post_warm = fresh_shared();
    assert!(collect(m.step(Event::Presented { waiter: w2, shared: Arc::clone(&post_warm) })).is_empty());
    assert_eq!(m.waiter_count(), 0, "State::Warmed must not retain new presented waiters");
    assert_eq!(Arc::strong_count(&post_warm), 1, "State::Warmed must release Arc<SharedCore> immediately");
    assert!(collect(m.step(Event::Unregister { waiter: w2 })).is_empty());
    assert_eq!(m.state(), State::Warmed);
}

#[test]
fn multi_island_handoff_keeps_warmup_alive_until_last_live_waiter_leaves() {
    let mut m = InputWarmup::default();
    let w1 = m.alloc_waiter();
    let w2 = m.alloc_waiter();
    let s1 = fresh_shared();
    let s2 = fresh_shared();

    let eff = collect(m.step(Event::Presented { waiter: w1, shared: s1 }));
    let [Effect::ScheduleIdle { attempt: a1 }] = eff.as_slice() else {
        panic!("expected ScheduleIdle, got {eff:?}");
    };
    // Second island presenting joins waiter list without resetting schedule.
    assert!(collect(m.step(Event::Presented { waiter: w2, shared: s2 })).is_empty());
    assert_eq!(m.waiter_count(), 2);

    // Stage 1 runs, schedules Stage 2.
    let eff = collect(m.step(Event::IdleDue { attempt: *a1 }));
    let Effect::ScheduleIdle { attempt: a2 } = eff[1] else {
        panic!("expected stage 2 schedule");
    };

    // First island unregisters mid-warmup: second island keeps warmup alive.
    assert!(collect(m.step(Event::Unregister { waiter: w1 })).is_empty());
    assert_eq!(m.waiter_count(), 1);
    assert_eq!(m.state(), State::Scheduled { attempt: a2, stage: WarmupStage::TouchReleaseAndSelection });

    // Second island ALSO unregisters before Stage 2 fires -> resets to Cold, emits CancelIdle + DropScratch.
    let eff = collect(m.step(Event::Unregister { waiter: w2 }));
    assert_eq!(eff, vec![Effect::CancelIdle, Effect::DropScratch]);
    assert_eq!(m.state(), State::Cold);
    assert_eq!(m.waiter_count(), 0);

    // Stale attempt from before reset is ignored.
    assert!(collect(m.step(Event::IdleDue { attempt: a2 })).is_empty());

    // A third island presenting later cleanly restarts warmup from Stage 1 with a fresh attempt.
    let w3 = m.alloc_waiter();
    let eff = collect(m.step(Event::Presented { waiter: w3, shared: fresh_shared() }));
    let [Effect::ScheduleIdle { attempt: a3 }] = eff.as_slice() else {
        panic!("expected fresh ScheduleIdle, got {eff:?}");
    };
    assert_ne!(*a3, a2);
    assert_eq!(m.state(), State::Scheduled { attempt: *a3, stage: WarmupStage::TouchDownAndHit });
}

#[test]
fn stale_attempts_are_ignored_across_all_states() {
    let mut m = InputWarmup::default();
    assert!(collect(m.step(Event::IdleDue { attempt: Attempt(99) })).is_empty());

    let w1 = m.alloc_waiter();
    let eff = collect(m.step(Event::Presented { waiter: w1, shared: fresh_shared() }));
    let [Effect::ScheduleIdle { attempt: a1 }] = eff.as_slice() else {
        panic!("expected ScheduleIdle");
    };
    assert!(collect(m.step(Event::IdleDue { attempt: Attempt(a1.0.wrapping_add(1)) })).is_empty());
    assert_eq!(m.state(), State::Scheduled { attempt: *a1, stage: WarmupStage::TouchDownAndHit });

    // Run to Warmed and ensure an old attempt still does nothing.
    let eff = collect(m.step(Event::IdleDue { attempt: *a1 }));
    let Effect::ScheduleIdle { attempt: a2 } = eff[1] else { panic!() };
    let eff = collect(m.step(Event::IdleDue { attempt: a2 }));
    let Effect::ScheduleIdle { attempt: a3 } = eff[1] else { panic!() };
    let _ = m.step(Event::IdleDue { attempt: a3 });
    assert_eq!(m.state(), State::Warmed);
    assert!(collect(m.step(Event::IdleDue { attempt: *a1 })).is_empty());
    assert!(collect(m.step(Event::IdleDue { attempt: a3 })).is_empty());
}

#[test]
fn quitting_bridges_do_not_schedule_or_keep_warmup_alive() {
    let mut m = InputWarmup::default();
    let quitting = fresh_shared();
    quitting.quitting.store(true, Ordering::Release);

    // Presenting an already-quitting bridge stays Cold.
    let w0 = m.alloc_waiter();
    assert!(collect(m.step(Event::Presented { waiter: w0, shared: quitting })).is_empty());
    assert_eq!(m.state(), State::Cold);
    assert_eq!(m.waiter_count(), 0);

    // Two islands present; one sets quitting=true, the other remains live -> warmup continues.
    let w1 = m.alloc_waiter();
    let w2 = m.alloc_waiter();
    let s1 = fresh_shared();
    let s2 = fresh_shared();
    let eff = collect(m.step(Event::Presented { waiter: w1, shared: Arc::clone(&s1) }));
    let [Effect::ScheduleIdle { attempt: a1 }] = eff.as_slice() else { panic!() };
    let _ = m.step(Event::Presented { waiter: w2, shared: Arc::clone(&s2) });

    s1.quitting.store(true, Ordering::Release);
    let eff = collect(m.step(Event::IdleDue { attempt: *a1 }));
    assert_eq!(eff[0], Effect::RunStage(WarmupStage::TouchDownAndHit));
    let Effect::ScheduleIdle { attempt: a2 } = eff[1] else { panic!() };
    assert_eq!(m.waiter_count(), 1);

    // Remaining island also quits before Stage 2 fires -> resets to Cold with CancelIdle + DropScratch.
    s2.quitting.store(true, Ordering::Release);
    let eff = collect(m.step(Event::IdleDue { attempt: a2 }));
    assert_eq!(eff, vec![Effect::CancelIdle, Effect::DropScratch]);
    assert_eq!(m.state(), State::Cold);
    assert_eq!(m.waiter_count(), 0);
}

#[test]
fn shutdown_cancels_scheduled_warmup_drops_scratch_and_invalidates_pending_attempt() {
    let mut m = InputWarmup::default();
    assert!(collect(m.step(Event::Shutdown)).is_empty());

    let w1 = m.alloc_waiter();
    let eff = collect(m.step(Event::Presented { waiter: w1, shared: fresh_shared() }));
    let [Effect::ScheduleIdle { attempt: a1 }] = eff.as_slice() else { panic!() };

    let eff = collect(m.step(Event::Shutdown));
    assert_eq!(eff, vec![Effect::CancelIdle, Effect::DropScratch]);
    assert_eq!(m.state(), State::Cold);
    assert_eq!(m.waiter_count(), 0);

    // Any late callback carrying the pre-shutdown attempt is ignored.
    assert!(collect(m.step(Event::IdleDue { attempt: *a1 })).is_empty());
}

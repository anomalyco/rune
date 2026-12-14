//! Unit tests for macOS `DrawableCountPolicy` settlement coordination:
//! synchronous `retire_now()` drain, memory-pressure gating during active drawing,
//! and unphased mouse-wheel scroll promotion.

use std::time::Duration;

use super::{DemoteOp, can_demote_on_rest, finish_demote_step, scroll_promotes_drawables};
use crate::window::Rest;
use crate::window::surface::launch_drawables::DrawableCountPolicy;

#[test]
fn synchronous_retire_now_drains_demoting_to_two_without_stalling() {
    let mut policy = DrawableCountPolicy::Three;
    // Initial IdleRest sees GPU still busy -> enters Demoting.
    assert_eq!(policy.idle_rest(false, true), None);
    assert_eq!(policy, DrawableCountPolicy::Demoting);

    // `retire_now()` completes synchronously (`RetireNowIsIdle -> true`), so `finish_demote_step`
    // must immediately step `GpuDrained` and apply latency `1` instead of stranding `Demoting`.
    let mut ops = Vec::new();
    finish_demote_step(&mut policy, None, true, true, |op| {
        ops.push(op);
        true
    });
    assert_eq!(
        ops,
        vec![DemoteOp::RetireNowIsIdle, DemoteOp::ApplyLatency(1)],
    );
    assert_eq!(policy, DrawableCountPolicy::Two);
}

#[test]
fn async_retire_now_keeps_demoting_until_retire_due_and_refused_retry_does_not_loop() {
    // When `retire_now()` leaves `Retire::Pending` (`RetireNowIsIdle -> false`), stay `Demoting`
    // so `Host::retire_due` completes the demotion later.
    let mut policy = DrawableCountPolicy::Demoting;
    let mut ops = Vec::new();
    finish_demote_step(&mut policy, None, true, true, |op| {
        ops.push(op);
        false
    });
    assert_eq!(ops, vec![DemoteOp::RetireNowIsIdle]);
    assert_eq!(policy, DrawableCountPolicy::Demoting);

    // If initial `ApplyLatency(1)` is refused (e.g., acquired drawable still held) and
    // `retire_now()` finishes synchronously while `ApplyLatency(1)` still refuses, stay
    // `Demoting` cleanly without looping.
    let mut deferred = DrawableCountPolicy::Three;
    assert_eq!(deferred.idle_rest(true, true), Some(1));
    assert_eq!(deferred, DrawableCountPolicy::Two);
    let mut retry_ops = Vec::new();
    finish_demote_step(&mut deferred, Some(1), false, true, |op| {
        retry_ops.push(op);
        matches!(op, DemoteOp::RetireNowIsIdle)
    });
    assert_eq!(
        retry_ops,
        vec![
            DemoteOp::ApplyLatency(1),
            DemoteOp::RetireNowIsIdle,
            DemoteOp::ApplyLatency(1),
        ],
    );
    assert_eq!(deferred, DrawableCountPolicy::Demoting);
}

#[test]
fn memory_pressure_during_active_drawing_never_demotes_drawable_count() {
    let now = crate::time::now();
    let drawing = Rest::Drawing {
        due: now + Duration::from_secs(2),
        soft_due: now + Duration::from_secs(30),
    };

    // Active drawing (with or without memory warning) must never demote.
    assert!(!can_demote_on_rest(drawing, false));
    assert!(!can_demote_on_rest(drawing, true));

    // OS memory-pressure warnings must not demote directly; only actual rest transitions do.
    assert!(!can_demote_on_rest(Rest::Idle, true));
    assert!(!can_demote_on_rest(Rest::Rested, true));

    // Actual `RestEffect::GiveBackUnused` (Idle) and `GiveBackAll` (Rested) permit demotion.
    assert!(can_demote_on_rest(Rest::Idle, false));
    assert!(can_demote_on_rest(Rest::Rested, false));
}

#[test]
fn unphased_mouse_wheel_scroll_promotes_drawables_immediately() {
    use crate::{Env, Runtime, ScrollSpec, col, el};

    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .size(200.0, 100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().size(200.0, 1200.0))
        },
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    // At rest, neither phased gestures nor scroll coasting/direct scroll are active.
    assert!(!scroll_promotes_drawables(rt.core(), false));

    // Phased trackpad gesture promotes immediately.
    assert!(scroll_promotes_drawables(rt.core(), true));

    // An unphased discrete mouse-wheel tick activates scroll motion (`WheelEase` / `scrolling`)
    // even though `wheel_gesture_active()` is false, promoting immediately to 3 drawables.
    rt.wheel(50.0, 50.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().wheel_gesture_active(),
        "unphased mouse wheel must not rely on phased trackpad gesture flag",
    );
    assert!(
        scroll_promotes_drawables(rt.core(), false),
        "unphased mouse-wheel scrolling must promote drawables immediately",
    );
}
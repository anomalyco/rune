//! An overlay that is covered or misses frames: its timers, back-off and once-a-turn occlusion
//! reading.

use super::*;
#[cfg(target_os = "macos")]
use super::tests::width_overlay;
use std::time::Duration;

/// Covered, or shown while the displays sleep: no frame comes, yet `wake_after` still fires
/// and can hide the overlay, and a missed frame waits instead of polling.
#[cfg(target_os = "macos")]
#[test]
fn overlay_occluded_runs_due_timers_without_frames() {
    use crate::window::{Missed, OCCLUDED_MAX, OCCLUDED_RETRY};
    #[derive(Default)]
    struct State { polls: usize, handle: Option<OverlayHandle<State>> }
    fn view(_: &State, _: &mut Cx<State>) -> El { crate::el() }
    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        if s.polls == 1 { tx.wake_after(Duration::from_millis(250)); } else { s.handle.as_ref().unwrap().hide(); }
        false
    }
    let app = AppSpec { poll: Some(poll), ..AppSpec::new("occluded", (30.0, 20.0), State::default, view) };
    let (mut overlay, handle) = Overlay::new(OverlaySpec::new("occluded", app.size, view), State::default(), &app);
    overlay.rt.state.handle = Some(handle.clone());
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.wall_start = None;
    // Shown onto sleeping displays: the first frame misses, and still polls.
    overlay.occluded(true);
    overlay.missed(Missed::Occluded, false, false);
    assert_eq!(overlay.rt.state.polls, 1);
    assert_eq!(overlay.rt.wake_deadline(), Some(0.25));
    overlay.backoff = Default::default();
    let start = crate::time::now() - Duration::from_millis(251);
    overlay.rt.wall_start = Some(start);
    assert!(overlay.wake_deadline().is_some_and(|at| at <= crate::time::now()), "the timer stays armed while occluded");
    overlay.dirty = false;
    overlay.wake_due(crate::time::now());
    assert_eq!(overlay.rt.state.polls, 2, "the due timer runs without waiting for a drawable");
    assert_eq!(handle.shared.core.requests.lock().unwrap().visible(), Some(false), "and its hide() goes through");
    assert_eq!(overlay.wake_deadline(), None);

    // Each missed frame waits, longer while it stays occluded; a timeout waits for the
    // display link that is still running.
    let mut waits = Vec::new();
    for _ in 0..6 {
        let before = crate::time::now();
        overlay.missed(Missed::Occluded, false, false);
        let retry = overlay.backoff.deadline().expect("an occluded miss re-checks later");
        assert_eq!(overlay.wake_deadline(), Some(retry));
        waits.push(retry - before);
    }
    assert!(waits[0] >= OCCLUDED_RETRY && waits.windows(2).all(|w| w[1] + Duration::from_millis(1) >= w[0]), "{waits:?}");
    assert!(waits[5] >= OCCLUDED_MAX && waits.iter().all(|&w| w <= OCCLUDED_MAX + Duration::from_millis(50)), "{waits:?}");
    overlay.missed(Missed::Timeout, true, false);
    assert_eq!(overlay.backoff.deadline(), None);
    overlay.occluded(false);
    assert!(overlay.dirty, "uncovered, it redraws once");
    let now = crate::time::now();
    let mut probe = overlay.backoff;
    probe.step(crate::window::BackoffEvent::Missed { missed: Missed::Occluded, paced: false, now });
    assert_eq!(probe.deadline(), Some(now + OCCLUDED_RETRY), "uncovered, the wait starts over");

    // An update arriving while it is covered arms its timer at once, not on a later retry.
    overlay.occluded(true);
    overlay.apply_wake(false, vec![Box::new(|_: &mut State, tx: &mut Tx| { tx.wake_after(Duration::from_secs(5)); true })]);
    let deadline = overlay.wake_deadline().expect("the update's timer is armed while occluded");
    assert!(deadline > crate::time::now() + Duration::from_secs(4), "{:?}", deadline - crate::time::now());
}

/// Uncovering a shown overlay clears a pending occlusion retry so the next eligible draw attempts
/// immediately, updating the policy previously locked in by `eec851cb7`. Staying covered still
/// backs off (`250 ms -> 500 ms`), and a fresh miss after uncover restarts at `250 ms`.
#[cfg(target_os = "macos")]
#[test]
fn uncovering_a_shown_overlay_clears_its_occlusion_retry() {
    use crate::window::{Missed, OCCLUDED_RETRY};
    let mut overlay = backoff_test_overlay("uncovered");
    let t0 = crate::time::now();
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.wall_start = None;
    overlay.occluded_at(true, t0);

    // Two covered misses: the second waits twice as long while the overlay stays covered.
    overlay.missed_at(Missed::Occluded, false, false, t0);
    let first = overlay.backoff.deadline().expect("a covered miss re-checks later");
    assert_eq!(first, t0 + OCCLUDED_RETRY);
    let t1 = first;
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    overlay.missed_at(Missed::Occluded, false, false, t1);
    let second = overlay.backoff.deadline().expect("so does the next");
    assert_eq!(second, t1 + OCCLUDED_RETRY * 2, "the covered wait doubles while it stays covered");
    assert_eq!(overlay.wake_deadline(), Some(second), "frames wait for that re-check");

    // Uncovered on a later turn at +3 ms: the pending occlusion retry clears immediately.
    let t2 = t1 + Duration::from_millis(3);
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    overlay.occluded_at(false, t2);
    assert_eq!(overlay.backoff.deadline(), None, "uncovering clears a pending occlusion retry");
    assert_eq!(overlay.wake_deadline(), None, "no stale occlusion timer remains armed");
    assert_eq!(gate_turn(&overlay, t2), frame::Turn::Draw, "visible overlay draws immediately at +3 ms");

    // A subsequent miss restarts bounded backoff at 250 ms, then 500 ms if still covered.
    overlay.occluded_at(true, t2);
    overlay.missed_at(Missed::Occluded, false, false, t2);
    assert_eq!(overlay.backoff.deadline(), Some(t2 + OCCLUDED_RETRY));
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    let t3 = t2 + OCCLUDED_RETRY;
    overlay.missed_at(Missed::Occluded, false, false, t3);
    assert_eq!(overlay.backoff.deadline(), Some(t3 + OCCLUDED_RETRY * 2));
}

/// Full `Overlay::occluded_at` coverage on macOS for same-turn uncover, duplicate visible reads,
/// non-occlusion deadlines, hidden/fading-out states, and repeated cover/uncover/hide/reveal cycles.
#[cfg(target_os = "macos")]
#[test]
fn macos_occluded_handler_narrow_recovery_policy() {
    use crate::window::{BackoffEvent, Missed, OCCLUDED_RETRY, TIMEOUT_RETRY, TIMER_FRAME};
    let mut overlay = backoff_test_overlay("macos-narrow-policy");
    let t0 = crate::time::now();
    overlay.rt.wall_start = None;
    overlay.presence = Presence::Shown { occluded: false };

    // Same-turn miss + uncover keeps the same-turn draw guard and arms an immediate next-turn wake.
    overlay.occluded_at(true, t0);
    overlay.missed_at(Missed::Occluded, false, false, t0);
    let t1 = t0 + Duration::from_millis(3);
    overlay.occluded_at(false, t1);
    assert!(overlay.turn_frame.missed(), "same-turn miss guard must hold");
    assert_eq!(gate_turn(&overlay, t1), frame::Turn::BackedOff, "same-turn draw must stay blocked");
    assert_eq!(overlay.backoff.deadline(), Some(t1), "immediate next-turn wake must replace 250 ms wait");
    assert_eq!(overlay.wake_deadline(), Some(t1));
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    overlay.wake_due(t1);
    assert_eq!(overlay.backoff.deadline(), None);
    assert_eq!(gate_turn(&overlay, t1), frame::Turn::Draw, "next turn permits immediate draw");

    // Duplicate visible reads (visible -> visible) do not disturb active backoff.
    let t2 = t1 + Duration::from_millis(10);
    overlay.missed_at(Missed::Occluded, false, false, t2);
    let before = overlay.backoff;
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    overlay.occluded_at(false, t2 + Duration::from_millis(2));
    assert_eq!(overlay.backoff, before, "duplicate visible read must preserve deadline and interval");

    // Non-occlusion deadlines stay intact across a real shown covered -> visible transition.
    for (missed, expected_wait) in [
        (Missed::Timeout, TIMEOUT_RETRY),
        (Missed::Outdated, OCCLUDED_RETRY),
        (Missed::Unconfigured, OCCLUDED_RETRY),
    ] {
        let base = t2 + Duration::from_secs(1);
        overlay.backoff = Default::default();
        overlay.presence = Presence::Shown { occluded: false };
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        overlay.occluded_at(true, base);
        overlay.missed_at(missed, false, false, base);
        let due = base + expected_wait;
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        overlay.occluded_at(false, base + Duration::from_millis(3));
        assert_eq!(overlay.backoff.deadline(), Some(due), "{missed:?} deadline must survive uncover");
    }
    let at_due = t2 + Duration::from_secs(2) + TIMER_FRAME;
    overlay.backoff = Default::default();
    overlay.occluded_at(true, t2 + Duration::from_secs(2));
    overlay.backoff_step(BackoffEvent::At(at_due));
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    overlay.occluded_at(false, t2 + Duration::from_secs(2) + Duration::from_millis(3));
    assert_eq!(overlay.backoff.deadline(), Some(at_due), "timer-frame deadline must survive uncover");

    // Fading-out and hidden overlays do not clear a pending occlusion retry.
    let fade_t = t2 + Duration::from_secs(3);
    overlay.backoff = Default::default();
    overlay.presence = Presence::FadingOut {
        until: fade_t + Duration::from_secs(1),
        length: Duration::from_secs(1),
        occluded: true,
    };
    overlay.missed_at(Missed::Occluded, false, false, fade_t);
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    overlay.occluded_at(false, fade_t + Duration::from_millis(3));
    assert_eq!(overlay.backoff.deadline(), Some(fade_t + OCCLUDED_RETRY));

    let hide_t = fade_t + Duration::from_secs(2);
    overlay.hide();
    overlay.backoff_step(BackoffEvent::Missed { missed: Missed::Occluded, paced: false, now: hide_t });
    let hidden_before = overlay.backoff;
    overlay.occluded_at(false, hide_t + Duration::from_millis(3));
    assert_eq!(overlay.backoff, hidden_before, "hidden overlay must ignore uncover for backoff");

    // Repeated cover/uncover/hide/reveal cycles keep resetting to 250 ms on real recovery.
    let mut now = hide_t + Duration::from_secs(1);
    for _ in 0..3 {
        overlay.presence = Presence::Shown { occluded: false };
        overlay.backoff_step(BackoffEvent::Revealed);
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        overlay.occluded_at(true, now);
        overlay.missed_at(Missed::Occluded, false, false, now);
        assert_eq!(overlay.backoff.deadline(), Some(now + OCCLUDED_RETRY));
        now += Duration::from_millis(3);
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        overlay.occluded_at(false, now);
        assert_eq!(overlay.backoff.deadline(), None);
        assert_eq!(gate_turn(&overlay, now), frame::Turn::Draw);
        overlay.hide();
        assert_eq!(overlay.backoff.deadline(), None);
        now += Duration::from_millis(50);
    }
}

/// Any miss that sets a retry backs off: frames wait for it, a fading-out overlay's too,
/// and a timer due meanwhile runs without asking for a frame that wouldn't come.
#[test]
fn overlay_misses_back_off_until_their_retry() {
    use crate::window::{Missed, OCCLUDED_RETRY, TIMEOUT_RETRY};
    #[derive(Default)]
    struct State { polls: usize }
    fn view(_: &State, _: &mut Cx<State>) -> El { crate::el() }
    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        tx.wake_after(Duration::from_millis(250));
        false
    }
    let app = AppSpec { poll: Some(poll), ..AppSpec::new("backoff", (30.0, 20.0), State::default, view) };
    let (mut overlay, _handle) = Overlay::new(OverlaySpec::new("backoff", app.size, view), State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    let t0 = crate::time::now();
    overlay.rt.wall_start = Some(t0);
    overlay.rt.frame.set_test_clock(crate::ManualClock::new(60.0));

    overlay.missed_at(Missed::Timeout, false, false, t0);
    assert_eq!(overlay.rt.state.polls, 1, "the missed frame still polls");
    assert_eq!(overlay.backoff.deadline(), Some(t0 + TIMEOUT_RETRY));
    assert!(overlay.backing_off(t0), "an unpaced timeout waits for its retry");

    let t1 = t0 + Duration::from_millis(100);
    overlay.missed_at(Missed::Outdated, true, true, t1);
    assert_eq!(overlay.rt.state.polls, 1, "a frame that already stepped doesn't step again");
    assert_eq!(overlay.backoff.deadline(), Some(t1 + OCCLUDED_RETRY));
    assert!(overlay.backing_off(t1), "an outdated surface waits even while a display link runs");

    // A timer comes due while it backs off: it runs now, and the next deadline is a frame on.
    let due = t0 + Duration::from_millis(251);
    overlay.rt.frame.test_clock_mut().unwrap().seek(0.251);
    overlay.dirty = false;
    overlay.wake_due(due);
    assert_eq!(overlay.rt.state.polls, 2, "the due timer runs without a frame");
    assert!(overlay.wake_deadline().is_some_and(|at| at > due), "and doesn't leave the loop spinning on it");

    // Fading out, an occluded miss can't mark it occluded, yet it still waits.
    overlay.presence = Presence::FadingOut { until: due + Duration::from_secs(1), length: Duration::from_secs(1), occluded: false };
    overlay.backoff = Default::default();
    overlay.missed_at(Missed::Occluded, false, false, due);
    assert!(overlay.presence.drawing() && overlay.backing_off(due));
    overlay.backoff_step(crate::window::BackoffEvent::At(due));
    assert!(!overlay.backing_off(due + Duration::from_millis(1)), "a due retry draws");
}

#[cfg(target_os = "macos")]
#[test]
fn an_overlay_reads_its_occlusion_once_a_turn() {
    let mut overlay = width_overlay("occlusion once");
    overlay.presence = Presence::Shown { occluded: false };
    overlay.sync_occlusion();
    assert!(overlay.occlusion_read && !overlay.presence.occluded());
    overlay.presence = Presence::Shown { occluded: true };
    overlay.sync_occlusion();
    assert!(overlay.presence.occluded(), "the turn's reading isn't taken again");
    overlay.occlusion_read = false;
    overlay.sync_occlusion();
    assert!(!overlay.presence.occluded(), "the next turn reads it again");
}

#[cfg(target_os = "macos")]
#[test]
fn a_turn_whose_frame_is_not_due_never_waits_on_the_present_thread() {
    use crate::platform::display_link::Opportunity;
    let mut waits = 0;
    assert_eq!(frame::claim(Some(Opportunity::Wait), || waits += 1), None);
    assert_eq!(waits, 0);
    let at = crate::time::now();
    assert_eq!(frame::claim(Some(Opportunity::Tick(at)), || waits += 1), Some(Some(at)));
    assert_eq!(frame::claim(Some(Opportunity::Now), || waits += 1), Some(None));
    assert_eq!(frame::claim(Some(Opportunity::UrgentNow), || waits += 1), Some(None));
    assert_eq!(frame::claim(None, || waits += 1), Some(None));
    assert_eq!(waits, 4);
}

#[derive(Default)]
struct BackoffState;

fn backoff_test_overlay(name: &'static str) -> Overlay<BackoffState> {
    fn view(_: &BackoffState, _: &mut Cx<BackoffState>) -> El { crate::el() }
    fn poll(_: &mut BackoffState, _: f64, _: &mut Tx) -> bool { false }
    let app = AppSpec { poll: Some(poll), ..AppSpec::new(name, (30.0, 20.0), BackoffState::default, view) };
    let (mut overlay, _handle) = Overlay::new(OverlaySpec::new(name, app.size, view), BackoffState, &app);
    overlay.rt.wall_start = None;
    overlay
}

fn gate_turn(overlay: &Overlay<BackoffState>, now: Instant) -> frame::Turn {
    frame::turn(
        frame::Gate {
            prewarm: false,
            occluded: overlay.presence.occluded(),
            awaiting_frame: false,
            dirty: overlay.dirty,
            idle: overlay.idle,
            retry: overlay.backoff.deadline(),
            missed_this_turn: overlay.turn_frame.missed(),
            held: false,
        },
        || now,
    )
}

/// Applies the shared cross-platform occlusion-to-backoff transition used by `OverlayCore::occluded_at`.
fn apply_occlusion_reading(overlay: &mut Overlay<BackoffState>, occluded: bool, now: Instant) {
    let prior = overlay.presence;
    if !overlay.presence.set_occluded(occluded) { return; }
    overlay.idle = true;
    overlay.quiet.step(frame::QuietEvent::Forget);
    if !occluded && overlay.presence.drawing() {
        overlay.dirty = true;
        if let Some(event) = frame::uncover_backoff(prior, overlay.turn_frame.missed(), now) {
            overlay.backoff_step(event);
        }
    }
}

/// Shown overlay records an occlusion miss at t = 0 and becomes visible on a later loop turn at
/// +3 ms: drawing is permitted immediately at +3 ms instead of waiting until +250 ms (#3943).
#[test]
fn shown_overlay_uncover_on_later_turn_permits_draw_at_3ms() {
    use crate::window::{Missed, OCCLUDED_RETRY};
    let mut overlay = backoff_test_overlay("later-turn-3ms");
    let t0 = crate::time::now();
    overlay.presence = Presence::Shown { occluded: false };
    apply_occlusion_reading(&mut overlay, true, t0);
    overlay.missed_at(Missed::Occluded, false, false, t0);
    assert_eq!(overlay.backoff.deadline(), Some(t0 + OCCLUDED_RETRY));
    assert_eq!(overlay.wake_deadline(), Some(t0 + OCCLUDED_RETRY));

    // Before uncovering on a later turn, an un-due check at +249 ms stays occluded without recheck.
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    assert_eq!(
        gate_turn(&overlay, t0 + Duration::from_millis(249)),
        frame::Turn::Occluded { recheck: false },
    );

    // Becoming visible on that later turn at +3 ms clears the occlusion retry immediately.
    let t3 = t0 + Duration::from_millis(3);
    apply_occlusion_reading(&mut overlay, false, t3);
    assert_eq!(overlay.backoff.deadline(), None);
    assert_eq!(overlay.wake_deadline(), None);
    assert!(!overlay.backing_off(t3));
    assert_eq!(gate_turn(&overlay, t3), frame::Turn::Draw);

    // A fresh miss after recovery starts bounded backoff over at 250 ms (not 500 ms).
    apply_occlusion_reading(&mut overlay, true, t3);
    overlay.missed_at(Missed::Occluded, false, false, t3);
    assert_eq!(overlay.backoff.deadline(), Some(t3 + OCCLUDED_RETRY));
}

/// Staying covered through consecutive occlusion misses keeps 250 ms -> 500 ms -> ... bounded backoff.
#[test]
fn covered_overlay_keeps_250ms_then_500ms_bounded_backoff() {
    use crate::window::{Missed, OCCLUDED_MAX, OCCLUDED_RETRY};
    let mut overlay = backoff_test_overlay("covered-backoff");
    let mut now = crate::time::now();
    overlay.presence = Presence::Shown { occluded: false };
    apply_occlusion_reading(&mut overlay, true, now);

    overlay.missed_at(Missed::Occluded, false, false, now);
    assert_eq!(overlay.backoff.deadline(), Some(now + OCCLUDED_RETRY));
    assert_eq!(overlay.wake_deadline(), Some(now + OCCLUDED_RETRY));

    now += OCCLUDED_RETRY;
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    assert_eq!(gate_turn(&overlay, now), frame::Turn::Occluded { recheck: true });
    overlay.missed_at(Missed::Occluded, false, false, now);
    assert_eq!(overlay.backoff.deadline(), Some(now + OCCLUDED_RETRY * 2));
    assert_eq!(overlay.wake_deadline(), Some(now + OCCLUDED_RETRY * 2));

    // Additional misses stay capped at OCCLUDED_MAX (2 s).
    for expected in [OCCLUDED_RETRY * 4, OCCLUDED_MAX, OCCLUDED_MAX] {
        now = overlay.backoff.deadline().expect("covered miss keeps retry");
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        overlay.missed_at(Missed::Occluded, false, false, now);
        assert_eq!(overlay.backoff.deadline(), Some(now + expected));
    }
}

/// Repeated cover / uncover / hide / reveal cycles clear occlusion retries on real recovery and
/// restart backoff cleanly at 250 ms without leaking stale deadlines.
#[test]
fn repeated_cover_uncover_hide_reveal_cycles_reset_cleanly() {
    use crate::window::{BackoffEvent, Missed, OCCLUDED_RETRY};
    let mut overlay = backoff_test_overlay("cycles");
    let mut now = crate::time::now();

    for _ in 0..4 {
        overlay.presence = Presence::Shown { occluded: false };
        overlay.backoff_step(BackoffEvent::Revealed);
        overlay.dirty = true;
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);

        // Cover and hit two misses (250 ms then 500 ms).
        apply_occlusion_reading(&mut overlay, true, now);
        overlay.missed_at(Missed::Occluded, false, false, now);
        assert_eq!(overlay.backoff.deadline(), Some(now + OCCLUDED_RETRY));
        now += OCCLUDED_RETRY;
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        overlay.missed_at(Missed::Occluded, false, false, now);
        assert_eq!(overlay.backoff.deadline(), Some(now + OCCLUDED_RETRY * 2));

        // Uncover on a later turn: clears the 500 ms wait and draws immediately.
        now += Duration::from_millis(3);
        overlay.turn_frame.step(frame::TurnEvent::NewEvents);
        apply_occlusion_reading(&mut overlay, false, now);
        assert_eq!(overlay.backoff.deadline(), None);
        assert_eq!(overlay.wake_deadline(), None);
        assert_eq!(gate_turn(&overlay, now), frame::Turn::Draw);

        // Re-cover, miss (fresh 250 ms), then hide and reveal.
        apply_occlusion_reading(&mut overlay, true, now);
        overlay.missed_at(Missed::Occluded, false, false, now);
        assert_eq!(overlay.backoff.deadline(), Some(now + OCCLUDED_RETRY));
        overlay.hide();
        assert_eq!(overlay.backoff.deadline(), None);
        assert_eq!(overlay.wake_deadline(), None);
        now += Duration::from_millis(100);
    }
}

/// Duplicate visible reads (`visible -> visible`) must not clear an active deadline or reset its
/// escalated backoff interval.
#[test]
fn duplicate_visible_reads_do_not_disturb_active_backoff() {
    use crate::window::{Missed, OCCLUDED_RETRY};
    let mut overlay = backoff_test_overlay("dup-visible");
    let t0 = crate::time::now();
    overlay.presence = Presence::Shown { occluded: false };
    overlay.missed_at(Missed::Occluded, false, false, t0);
    let expected_due = t0 + OCCLUDED_RETRY;
    let snapshot = overlay.backoff;

    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    let t1 = t0 + Duration::from_millis(3);
    apply_occlusion_reading(&mut overlay, false, t1);
    apply_occlusion_reading(&mut overlay, false, t1 + Duration::from_millis(1));
    assert_eq!(overlay.backoff, snapshot, "visible -> visible must leave deadline and interval untouched");
    assert_eq!(overlay.backoff.deadline(), Some(expected_due));
    assert_eq!(gate_turn(&overlay, t1 + Duration::from_millis(1)), frame::Turn::BackedOff);

    // Next occlusion miss still sees the doubled 500 ms interval (was not reset by duplicate read).
    overlay.missed_at(Missed::Occluded, false, false, expected_due);
    assert_eq!(overlay.backoff.deadline(), Some(expected_due + OCCLUDED_RETRY * 2));
}

/// Pending non-occlusion retry and pacing deadlines survive a shown `covered -> visible` transition
/// on both later turns and the same turn as a miss — including `Outdated` / `Unconfigured`, whose
/// duration matches `OCCLUDED_RETRY`.
#[test]
fn uncover_preserves_pending_non_occlusion_deadlines() {
    use crate::window::{BackoffEvent, Missed, OCCLUDED_RETRY, TIMEOUT_RETRY, TIMER_FRAME};
    let t0 = crate::time::now();
    let cases: [(&str, BackoffEvent, Duration); 5] = [
        ("timeout", BackoffEvent::Missed { missed: Missed::Timeout, paced: false, now: t0 }, TIMEOUT_RETRY),
        ("outdated", BackoffEvent::Missed { missed: Missed::Outdated, paced: false, now: t0 }, OCCLUDED_RETRY),
        ("unconfigured", BackoffEvent::Missed { missed: Missed::Unconfigured, paced: false, now: t0 }, OCCLUDED_RETRY),
        ("hidden_missed", BackoffEvent::HiddenMissed { preparing: false, now: t0 }, TIMEOUT_RETRY),
        ("timer_at", BackoffEvent::At(t0 + TIMER_FRAME), TIMER_FRAME),
    ];

    for same_turn in [false, true] {
        for (label, event, wait) in cases {
            let mut overlay = backoff_test_overlay("non-occlusion");
            overlay.presence = Presence::Shown { occluded: false };
            apply_occlusion_reading(&mut overlay, true, t0);
            overlay.backoff_step(event);
            if same_turn {
                overlay.turn_frame.step(frame::TurnEvent::FrameMissed);
            }
            let due = t0 + wait;
            let t_uncover = t0 + Duration::from_millis(3);
            apply_occlusion_reading(&mut overlay, false, t_uncover);
            assert_eq!(
                overlay.backoff.deadline(),
                Some(due),
                "{label} (same_turn={same_turn}): non-occlusion deadline must survive uncover",
            );
            assert_eq!(overlay.wake_deadline(), Some(due));
            assert_eq!(gate_turn(&overlay, t_uncover), frame::Turn::BackedOff);

            overlay.turn_frame.step(frame::TurnEvent::NewEvents);
            assert_eq!(gate_turn(&overlay, due - Duration::from_millis(1)), frame::Turn::BackedOff);
            assert_eq!(gate_turn(&overlay, due), frame::Turn::Draw);
        }
    }

    // Overwriting an occlusion miss with a timeout tags the new deadline as non-occlusion;
    // overwriting a timeout with an occlusion miss allows uncover to clear it.
    let mut overlay = backoff_test_overlay("overwrite-cause");
    overlay.presence = Presence::Shown { occluded: true };
    overlay.missed_at(Missed::Occluded, false, false, t0);
    let t1 = t0 + Duration::from_millis(1);
    overlay.missed_at(Missed::Timeout, false, false, t1);
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    apply_occlusion_reading(&mut overlay, false, t1 + Duration::from_millis(2));
    assert_eq!(overlay.backoff.deadline(), Some(t1 + TIMEOUT_RETRY));

    apply_occlusion_reading(&mut overlay, true, t1 + Duration::from_millis(3));
    overlay.missed_at(Missed::Occluded, false, false, t1 + Duration::from_millis(3));
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    apply_occlusion_reading(&mut overlay, false, t1 + Duration::from_millis(6));
    assert_eq!(overlay.backoff.deadline(), None);
}

/// Hidden and fading-out overlays must never clear a pending occlusion retry deadline on an
/// unoccluded reading.
#[test]
fn hidden_and_fading_out_overlays_preserve_occlusion_deadline() {
    use crate::window::{BackoffEvent, Missed, OCCLUDED_RETRY};
    let t0 = crate::time::now();
    let t_uncover = t0 + Duration::from_millis(3);

    // Hidden overlay leaves backoff completely untouched.
    let mut hidden = backoff_test_overlay("hidden-preserve");
    hidden.presence = Presence::Hidden { release_at: None };
    hidden.backoff_step(BackoffEvent::Missed { missed: Missed::Occluded, paced: false, now: t0 });
    let hidden_before = hidden.backoff;
    apply_occlusion_reading(&mut hidden, false, t_uncover);
    assert_eq!(hidden.backoff, hidden_before);

    // Fading-out overlay (covered -> visible and visible -> visible) preserves pending occlusion retry.
    for started_occluded in [true, false] {
        let mut fading = backoff_test_overlay("fading-preserve");
        fading.presence = Presence::FadingOut {
            until: t0 + Duration::from_secs(1),
            length: Duration::from_secs(1),
            occluded: started_occluded,
        };
        fading.missed_at(Missed::Occluded, false, false, t0);
        let due = t0 + OCCLUDED_RETRY;
        fading.turn_frame.step(frame::TurnEvent::NewEvents);
        apply_occlusion_reading(&mut fading, false, t_uncover);
        assert!(!fading.presence.occluded());
        assert_eq!(
            fading.backoff.deadline(),
            Some(due),
            "fading-out (started_occluded={started_occluded}) must keep pending occlusion retry",
        );
        assert_eq!(gate_turn(&fading, t_uncover), frame::Turn::BackedOff);
        assert_eq!(gate_turn(&fading, due), frame::Turn::Draw);
    }
}

/// When a shown overlay uncovers in the same loop turn as an occlusion miss, the current-turn draw
/// guard stays active (never spinning in one turn) while an immediate wake is scheduled for the
/// next turn.
#[test]
fn same_turn_miss_and_uncover_guards_draw_and_schedules_immediate_wake() {
    use crate::window::{Missed, OCCLUDED_RETRY};
    let mut overlay = backoff_test_overlay("same-turn");
    let t0 = crate::time::now();
    overlay.presence = Presence::Shown { occluded: false };
    apply_occlusion_reading(&mut overlay, true, t0);
    overlay.missed_at(Missed::Occluded, false, false, t0);
    assert_eq!(overlay.backoff.deadline(), Some(t0 + OCCLUDED_RETRY));

    // Same loop turn (no NewEvents yet) at +3 ms.
    let t1 = t0 + Duration::from_millis(3);
    apply_occlusion_reading(&mut overlay, false, t1);
    assert!(overlay.turn_frame.missed(), "same-turn miss guard must stay set");
    assert_eq!(gate_turn(&overlay, t1), frame::Turn::BackedOff, "must not retry inside the miss turn");
    assert_eq!(overlay.backoff.deadline(), Some(t1), "pending 250 ms wait pulls forward to an immediate wake");
    assert_eq!(overlay.wake_deadline(), Some(t1), "event loop must wake immediately for the next turn");
    assert!(!overlay.backing_off(t1));

    // A duplicate visible read in the same turn must keep the immediate wake at t1.
    apply_occlusion_reading(&mut overlay, false, t1 + Duration::from_millis(1));
    assert_eq!(overlay.backoff.deadline(), Some(t1));

    // Next turn without wake_due (e.g. WaitCancelled): gate already permits drawing at t1.
    overlay.turn_frame.step(frame::TurnEvent::NewEvents);
    assert_eq!(gate_turn(&overlay, t1), frame::Turn::Draw);

    // Next turn with wake_due (ResumeTimeReached): lapses the immediate wake and keeps dirty set.
    overlay.dirty = false;
    overlay.wake_due(t1);
    assert_eq!(overlay.backoff.deadline(), None);
    assert_eq!(overlay.wake_deadline(), None);
    assert!(overlay.dirty);
    assert_eq!(gate_turn(&overlay, t1), frame::Turn::Draw);

    // A fresh miss on the next turn starts over at 250 ms (not 500 ms).
    apply_occlusion_reading(&mut overlay, true, t1);
    overlay.missed_at(Missed::Occluded, false, false, t1);
    assert_eq!(overlay.backoff.deadline(), Some(t1 + OCCLUDED_RETRY));

    // If an occlusion deadline is already in the past on same-turn uncover, it is never pushed later.
    let late = t1 + OCCLUDED_RETRY + Duration::from_millis(10);
    apply_occlusion_reading(&mut overlay, false, late);
    assert_eq!(overlay.backoff.deadline(), Some(t1 + OCCLUDED_RETRY));
}

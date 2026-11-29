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

/// Uncovering an overlay keeps the retry a missed frame already asked for: the wait was set for
/// a frame nobody could draw, and being uncovered doesn't show that the surface can. Only the
/// wait after it starts over.
#[cfg(target_os = "macos")]
#[test]
fn uncovering_an_overlay_keeps_its_outstanding_retry() {
    use crate::window::{Missed, OCCLUDED_RETRY};
    #[derive(Default)]
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El { crate::el() }
    fn poll(_: &mut State, _: f64, _: &mut Tx) -> bool { false }
    let app = AppSpec { poll: Some(poll), ..AppSpec::new("uncovered", (30.0, 20.0), State::default, view) };
    let (mut overlay, _handle) = Overlay::new(OverlaySpec::new("uncovered", app.size, view), State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.wall_start = None;
    overlay.occluded(true);
    // Two covered misses: the second waits longer than the first.
    overlay.missed(Missed::Occluded, false, false);
    let first = overlay.backoff.deadline().expect("a covered miss re-checks later");
    overlay.missed(Missed::Occluded, false, false);
    let retry = overlay.backoff.deadline().expect("so does the next");
    assert!(retry > first, "the covered wait doubles while it stays covered");
    assert_eq!(overlay.wake_deadline(), Some(retry), "frames wait for that re-check");
    // Uncovered, the retry the missed frame set stands...
    overlay.occluded(false);
    assert_eq!(overlay.backoff.deadline(), Some(retry), "uncovering keeps the outstanding retry");
    assert_eq!(overlay.wake_deadline(), Some(retry), "and the re-check it asks for is still due");
    // ...and the wait after it starts over at the shortest occluded retry.
    let now = crate::time::now();
    overlay.missed(Missed::Occluded, false, false);
    let next = overlay.backoff.deadline().expect("a covered miss waits again");
    assert!(next >= now + OCCLUDED_RETRY && next < now + OCCLUDED_RETRY * 2, "{:?}", next - now);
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

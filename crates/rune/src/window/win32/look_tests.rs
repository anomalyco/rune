use super::{AGAIN, AGAIN_MAX, FRESH, Look, LookEffect, LookEvent};
use crate::window::state::{Cover, Life};

#[test]
fn hidden_window_drops_covered_look_wake() {
    let t0 = crate::time::now();
    let mut life = Life::Unopened;
    assert!(life.show());
    let mut look = Look::default();

    // A shown window with a running animation loop is covered by another window.
    let (next, effect) = look.step(LookEvent::Frame { now: t0 });
    assert_eq!(effect, LookEffect::Look);
    let (next, effect) = next.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t0 });
    assert_eq!(effect, LookEffect::None);
    look = next;
    life.cover(Cover::Windows, true);
    assert!(life.covered());
    assert_eq!(look.deadline(life), Some(t0 + AGAIN), "covered moving window arms a re-look wake");

    // Hiding the window leaves `Life::Hidden` (`!life.covered()`). Even if `Look` still holds
    // `Look::Covered { again: Some(..) }`, `deadline` must return `None` so `Host::wake_deadline`
    // never arms an expired `WaitUntil` that `new_events` won't consume.
    life.hide(|| 1);
    assert!(!life.covered());
    assert_eq!(look.deadline(life), None, "a hidden window must not arm a covered look wake");

    // Uncovering via `show()` without a prior look also clears the covered wake immediately,
    // and non-shown states never arm one either.
    let mut uncovered = life;
    assert!(uncovered.show());
    assert_eq!(look.deadline(uncovered), None, "an uncovered window must not arm a covered look wake");
    assert_eq!(look.deadline(Life::Unopened), None);
    let mut finished = uncovered;
    finished.finish();
    assert_eq!(look.deadline(finished), None);
}

#[test]
fn covered_look_backs_off_and_stale_resets_wait() {
    let t0 = crate::time::now();
    let mut life = Life::Unopened;
    life.show();
    life.cover(Cover::Windows, true);

    let (look, _) = Look::Due.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t0 });
    let t1 = t0 + AGAIN;
    assert_eq!(look.deadline(life), Some(t1));

    // When the wake fires at `t1`, stepping `Frame` asks to look again and doubles the wait.
    let (look, effect) = look.step(LookEvent::Frame { now: t1 });
    assert_eq!(effect, LookEffect::Look);
    let (look, _) = look.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t1 });
    let t2 = t1 + AGAIN * 2;
    assert_eq!(look.deadline(life), Some(t2));

    // Further covered looks cap at `AGAIN_MAX`.
    let (look, _) = look.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t2 });
    let (look, _) = look.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t2 + AGAIN_MAX });
    assert_eq!(look.deadline(life), Some(t2 + AGAIN_MAX + AGAIN_MAX));

    // Marking stale (as `Host::wind_down` does on hide) clears the deadline and resets the wait.
    let (look, effect) = look.step(LookEvent::Stale);
    assert_eq!((look, effect), (Look::Due, LookEffect::None));
    assert_eq!(look.deadline(life), None);
    let t3 = t2 + AGAIN_MAX * 2;
    let (look, _) = look.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t3 });
    assert_eq!(look.deadline(life), Some(t3 + AGAIN), "after stale, re-look wait starts at AGAIN");

    // A covered window with no running animation loop arms no wake at all.
    let (idle, _) = look.step(LookEvent::Found { seen: false, moving: false, shell_hidden: false, now: t3 });
    assert_eq!(idle.deadline(life), None);

    // Once seen again, no wake is armed and frames within `FRESH` skip looking.
    let (seen, _) = look.step(LookEvent::Found { seen: true, moving: true, shell_hidden: false, now: t3 });
    assert_eq!(seen.deadline(life), None);
    assert_eq!(seen.step(LookEvent::Frame { now: t3 + FRESH / 2 }).1, LookEffect::None);
    assert_eq!(seen.step(LookEvent::Frame { now: t3 + FRESH }).1, LookEffect::Look);
}

#[test]
fn covered_draw_defers_while_session_inactive_and_resumes_on_unlock() {
    use std::time::Duration;
    use crate::window::win32::covered_draw::{CoveredDraw, CoveredDrawEvent};

    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_secs(1);
    let t2 = t1 + Duration::from_secs(10);

    // Owed -> lock -> Deferred (no deadline) -> unlock while still covered -> Owed.
    let owed = CoveredDraw::Current.step(CoveredDrawEvent::Asked(t0));
    assert!(owed.deadline().is_some());
    let deferred = owed.step(CoveredDrawEvent::Defer);
    assert_eq!(deferred, CoveredDraw::Deferred);
    assert_eq!(deferred.deadline(), None);
    assert!(!deferred.drawing());
    assert_eq!(deferred.step(CoveredDrawEvent::Due), CoveredDraw::Deferred);
    let resumed = deferred.step(CoveredDrawEvent::Resume(t2));
    assert_eq!(resumed, CoveredDraw::Current.step(CoveredDrawEvent::Asked(t2)));
    assert!(resumed.deadline().is_some());

    // Drawing -> lock -> Deferred (no deadline, not drawing) -> unlock uncovered -> Current.
    let drawing = owed.step(CoveredDrawEvent::Due);
    assert!(drawing.drawing());
    let deferred_drawing = drawing.step(CoveredDrawEvent::Defer);
    assert_eq!(deferred_drawing, CoveredDraw::Deferred);
    assert_eq!(deferred_drawing.deadline(), None);
    assert!(!deferred_drawing.drawing());
    assert_eq!(deferred_drawing.step(CoveredDrawEvent::Drawn), CoveredDraw::Current);

    // Current -> Asked while locked (Asked + Defer) -> Deferred -> unlock still covered -> Owed.
    let asked_locked = CoveredDraw::Current
        .step(CoveredDrawEvent::Asked(t1))
        .step(CoveredDrawEvent::Defer);
    assert_eq!(asked_locked, CoveredDraw::Deferred);
    assert_eq!(asked_locked.deadline(), None);
    let resumed_locked = asked_locked.step(CoveredDrawEvent::Resume(t2));
    assert_eq!(resumed_locked, CoveredDraw::Current.step(CoveredDrawEvent::Asked(t2)));
    assert!(resumed_locked.deadline().is_some());

    // Current with no owed frame stays Current across lock/unlock (no spurious draw).
    assert_eq!(CoveredDraw::Current.step(CoveredDrawEvent::Defer), CoveredDraw::Current);
    assert_eq!(CoveredDraw::Current.step(CoveredDrawEvent::Resume(t2)), CoveredDraw::Current);

    // Existing Owed deadline is preserved if Resume arrives without deferral (e.g. rapid lock/unlock).
    assert_eq!(owed.step(CoveredDrawEvent::Resume(t2)), owed);
    // An active-session Asked while Deferred promotes directly to Owed.
    assert_eq!(
        CoveredDraw::Deferred.step(CoveredDrawEvent::Asked(t2)),
        CoveredDraw::Current.step(CoveredDrawEvent::Asked(t2)),
    );
}

#[test]
fn shell_hidden_suppresses_relook_timer_and_masks_app_cloak() {
    use crate::platform::win32::occlusion::is_system_cloaked;

    let t0 = crate::time::now();
    let mut life = Life::Unopened;
    assert!(life.show());
    life.cover(Cover::Windows, true);

    // Shell-hidden moving window arms no re-look timer (`0 Hz`).
    let (hidden, effect) = Look::Due.step(LookEvent::Found { seen: false, moving: true, shell_hidden: true, now: t0 });
    assert_eq!((hidden, effect), (Look::Covered { again: None }, LookEffect::None));
    assert_eq!(hidden.deadline(life), None);

    // Entering shell-hidden while an active z-order re-look timer is armed drops `again` to `None`.
    let (z_covered, _) = Look::Due.step(LookEvent::Found { seen: false, moving: true, shell_hidden: false, now: t0 });
    assert_eq!(z_covered.deadline(life), Some(t0 + AGAIN));
    let (still_hidden, effect) = z_covered.step(LookEvent::Found { seen: false, moving: true, shell_hidden: true, now: t0 + AGAIN });
    assert_eq!((still_hidden, effect), (Look::Covered { again: None }, LookEffect::None));
    assert_eq!(still_hidden.deadline(life), None);

    // `DWM_CLOAKED_APP` (`0x1`) is masked out; shell (`0x2`) and inherited (`0x4`) count as cloaked.
    assert!(!is_system_cloaked(0));
    assert!(!is_system_cloaked(0x1));
    assert!(is_system_cloaked(0x2));
    assert!(is_system_cloaked(0x4));
    assert!(is_system_cloaked(0x1 | 0x2));
    assert!(is_system_cloaked(0x1 | 0x4));
    assert!(is_system_cloaked(0x2 | 0x4));
}

#[test]
fn covered_draw_asked_stays_deferred_while_os_notified_hidden() {
    use std::time::Duration;
    use crate::window::win32::covered_draw::{CoveredDraw, CoveredDrawEvent};
    use super::step_covered_draw_asked;

    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(50);
    let t2 = t1 + Duration::from_millis(500);

    // Owed -> Defer -> Asked while OS-notified hidden stays Deferred with no wake deadline.
    let deferred = CoveredDraw::Current
        .step(CoveredDrawEvent::Asked(t0))
        .step(CoveredDrawEvent::Defer);
    let still_deferred = step_covered_draw_asked(deferred, true, t1);
    assert_eq!(still_deferred, CoveredDraw::Deferred);
    assert_eq!(still_deferred.deadline(), None);

    // Current -> Asked while OS-notified hidden parks directly in Deferred with no wake deadline.
    let parked = step_covered_draw_asked(CoveredDraw::Current, true, t1);
    assert_eq!(parked, CoveredDraw::Deferred);
    assert_eq!(parked.deadline(), None);

    // Once OS-notified occlusion lifts (defer == false), Asked or Resume arms a deadline again.
    let rearmed = step_covered_draw_asked(still_deferred, false, t2);
    assert_eq!(rearmed, CoveredDraw::Current.step(CoveredDrawEvent::Asked(t2)));
    assert!(rearmed.deadline().is_some());
    assert!(still_deferred.step(CoveredDrawEvent::Resume(t2)).deadline().is_some());
}

#[test]
fn draws_while_covered_only_for_unminimized_z_order_cover() {
    use super::draws_while_covered;

    let mut life = Life::Unopened;
    assert!(!draws_while_covered(life, false, false));

    assert!(life.show());
    assert!(!draws_while_covered(life, false, false), "uncovered window is live");

    life.cover(Cover::Windows, true);
    assert!(draws_while_covered(life, false, false), "z-order covered window uses CoveredDraw");
    assert!(!draws_while_covered(life, true, false), "minimized window must not retain images");
    assert!(!draws_while_covered(life, false, true), "deferred/locked window must not retain images");

    life.cover(Cover::System, true);
    assert!(!draws_while_covered(life, false, false), "system-occluded window must not retain images");
    life.cover(Cover::System, false);
    assert!(draws_while_covered(life, false, false));

    life.cover(Cover::Surface, true);
    assert!(!draws_while_covered(life, false, false), "surface-occluded window must not retain images");
    life.cover(Cover::Surface, false);
    assert!(draws_while_covered(life, false, false));

    life.hide(|| 1);
    assert!(!draws_while_covered(life, false, false), "hidden window must not retain images");
}

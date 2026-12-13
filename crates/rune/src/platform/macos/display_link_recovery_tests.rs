//! Deterministic unit tests for macOS `DisplayLink` sleep/wake recovery, display reconfiguration
//! notice coalescing, failed-`start()` reset + retry cooldown, and idempotent `Drop` teardown.

use std::time::Duration;

use super::{
    AttachmentEffect, AttachmentEvent, AttachmentState, DisplayNotice, RETRY_COOLDOWN, WakeSignal,
    retry_due, step_attachment,
};
use crate::frame::surface_stats::Pacing;
use crate::machine::Effects;
use crate::platform::display_link_machine::{DisplayLinkCore, LinkEffect, LinkState, pacing_of};

fn collect(fx: Effects<AttachmentEffect>) -> Vec<AttachmentEffect> {
    fx.into_iter().collect()
}

#[test]
fn sleep_wake_rebuild_detaches_old_link_and_restarts_only_when_previously_active() {
    // Active stream hit by sleep/wake or Occluded(false): detaches old CVDisplayLink +
    // invalidates PromotionHint, resets core, creates fresh link, clears failure, and restarts.
    let mut state = AttachmentState::Attached;
    assert!(state.is_attached());
    assert!(!state.is_broken());

    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuild { was_active: true })),
        vec![
            AttachmentEffect::StopAndDetachLink,
            AttachmentEffect::ResetCore,
            AttachmentEffect::CreateLink { restart: true },
        ],
    );
    assert_eq!(state, AttachmentState::Rebuilding);
    assert!(!state.is_attached());

    // Re-entrant rebuild while already rebuilding is a strict no-op.
    assert!(step_attachment(&mut state, AttachmentEvent::Rebuild { was_active: true }).is_empty());

    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuilt { restart: true })),
        vec![AttachmentEffect::ClearFailure, AttachmentEffect::RestartLink],
    );
    assert_eq!(state, AttachmentState::Attached);

    // Idle/stopped window uncovered (Occluded(false)): still tears down and rebuilds CVDisplayLink
    // and invalidates CADisplayLink, but leaves the new link Stopped (no RestartLink).
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuild { was_active: false })),
        vec![
            AttachmentEffect::StopAndDetachLink,
            AttachmentEffect::ResetCore,
            AttachmentEffect::CreateLink { restart: false },
        ],
    );
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuilt { restart: false })),
        vec![AttachmentEffect::ClearFailure],
    );
    assert_eq!(state, AttachmentState::Attached);

    // Stray Rebuilt when not Rebuilding is ignored.
    assert!(step_attachment(&mut state, AttachmentEvent::Rebuilt { restart: true }).is_empty());
}

#[test]
fn failed_start_detaches_marks_broken_reports_failed_pacing_and_retries_after_cooldown() {
    let t0 = crate::time::now();
    let period = Duration::from_nanos(1_000_000_000 / 120);
    let mut core = DisplayLinkCore::new(period);
    let mut state = AttachmentState::Attached;

    // Host arms an urgent frame and tries to start the link.
    core.admit_once();
    assert_eq!(collect_link(core.start()), vec![LinkEffect::StartLink]);
    assert_eq!(core.state(), LinkState::Active);

    // CoreVideo rejects CVDisplayLinkStart with kCVReturnDisplayLinkNotRunning (-6672).
    const ERR: i32 = -6672;
    let fx = collect(step_attachment(&mut state, AttachmentEvent::Failed { status: ERR }));
    assert_eq!(
        fx,
        vec![
            AttachmentEffect::StopAndDetachLink,
            AttachmentEffect::ResetCore,
            AttachmentEffect::RecordFailure { status: ERR },
        ],
    );
    assert_eq!(state, AttachmentState::Broken { status: ERR });
    assert!(state.is_broken());
    assert_eq!(state.failure_status(), Some(ERR));
    assert!(!state.is_attached());

    // Applying ResetCore + RecordFailure clears urgent state and reports Pacing::Failed(ERR).
    core.start_failed();
    assert!(core.take_urgent());
    core.reset_display_drain();
    let last_failure = Some((ERR, t0));
    assert_eq!(core.state(), LinkState::Stopped);
    let reported = pacing_of(
        (!state.is_broken()).then_some(core.state()),
        last_failure.map(|(s, _)| s),
        true,
    );
    assert_eq!(reported, Pacing::Failed(ERR));

    // Caller clears Option<DisplayLink> to None; retry stays throttled until RETRY_COOLDOWN.
    assert!(!retry_due(last_failure, t0));
    assert!(!retry_due(last_failure, t0 + RETRY_COOLDOWN - Duration::from_millis(1)));
    assert!(retry_due(last_failure, t0 + RETRY_COOLDOWN));
    assert!(retry_due(None, t0));

    // Once DisplayLink::drop runs on the displaced broken handle, it does NOT double-detach.
    assert!(step_attachment(&mut state, AttachmentEvent::Detach).is_empty());
    assert_eq!(state, AttachmentState::Detached);
}

#[test]
fn failed_rebuild_during_sleep_does_not_double_detach_and_recovers_on_later_wake() {
    let mut state = AttachmentState::Attached;
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuild { was_active: true })),
        vec![
            AttachmentEffect::StopAndDetachLink,
            AttachmentEffect::ResetCore,
            AttachmentEffect::CreateLink { restart: true },
        ],
    );

    // Creation fails while all displays are still asleep: old link is already detached, so only
    // RecordFailure is emitted (no redundant StopAndDetachLink).
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Failed { status: -6660 })),
        vec![AttachmentEffect::RecordFailure { status: -6660 }],
    );
    assert_eq!(state, AttachmentState::Broken { status: -6660 });

    // A second failure while Broken updates the status without detaching again.
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Failed { status: -6661 })),
        vec![AttachmentEffect::RecordFailure { status: -6661 }],
    );
    assert_eq!(state, AttachmentState::Broken { status: -6661 });

    // An immediate wake/uncover rebuilds straight from Broken (no StopAndDetachLink needed).
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuild { was_active: false })),
        vec![
            AttachmentEffect::ResetCore,
            AttachmentEffect::CreateLink { restart: false },
        ],
    );
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Rebuilt { restart: false })),
        vec![AttachmentEffect::ClearFailure],
    );
    assert_eq!(state, AttachmentState::Attached);
}

#[test]
fn drop_detach_always_fires_when_attached_even_if_core_stopped_and_is_idempotent() {
    let core = DisplayLinkCore::new(Duration::from_nanos(1_000_000_000 / 60));
    assert_eq!(core.state(), LinkState::Stopped);

    // Even when DisplayLinkCore is already Stopped, Detach MUST emit StopAndDetachLink so
    // CVDisplayLinkStop + CVDisplayLinkSetOutputCallback(None, null_mut()) always run before
    // Box<Callback> drops.
    let mut state = AttachmentState::Attached;
    assert_eq!(
        collect(step_attachment(&mut state, AttachmentEvent::Detach)),
        vec![AttachmentEffect::StopAndDetachLink],
    );
    assert_eq!(state, AttachmentState::Detached);

    // Repeated Detach and any post-detach events are strict no-ops.
    for ev in [
        AttachmentEvent::Detach,
        AttachmentEvent::Rebuild { was_active: true },
        AttachmentEvent::Rebuilt { restart: true },
        AttachmentEvent::Failed { status: -6660 },
    ] {
        assert!(step_attachment(&mut state, ev).is_empty(), "post-detach event {ev:?} must be no-op");
        assert_eq!(state, AttachmentState::Detached);
    }

    // Detaching mid-rebuild transitions cleanly to Detached with no extra StopAndDetachLink.
    let mut mid = AttachmentState::Attached;
    assert!(!collect(step_attachment(&mut mid, AttachmentEvent::Rebuild { was_active: false })).is_empty());
    assert_eq!(mid, AttachmentState::Rebuilding);
    assert!(step_attachment(&mut mid, AttachmentEvent::Detach).is_empty());
    assert_eq!(mid, AttachmentState::Detached);
}

#[test]
fn wake_signal_marks_stale_silently_when_idle_or_sleeping_and_coalesces_running_wakes() {
    let sig = WakeSignal::default();
    assert!(!sig.take_stale(), "fresh signal is clean");

    // Idle/stopped window: sleep, wake, and reconfig notices mark stale with ZERO wakes.
    assert!(!sig.record_notice(DisplayNotice::Sleep));
    assert!(!sig.record_notice(DisplayNotice::Wake));
    assert!(!sig.record_notice(DisplayNotice::Reconfigured));
    assert!(sig.take_stale(), "stale flag observed once");
    assert!(!sig.take_stale(), "stale flag cleared after consume");

    // Running (Active or Coasting) window: Sleep still emits no wake, only latches stale.
    sig.set_hw_running(true);
    assert!(!sig.record_notice(DisplayNotice::Sleep));
    assert!(sig.take_stale());

    // Wake burst (DidWake + ScreensDidWake + DidChangeScreenParameters) coalesces into ONE wake.
    assert!(sig.record_notice(DisplayNotice::Wake), "first wake triggers DisplayTick");
    assert!(!sig.record_notice(DisplayNotice::Wake), "duplicate wake coalesced");
    assert!(!sig.record_notice(DisplayNotice::Reconfigured), "burst reconfig coalesced");
    assert!(sig.take_stale());
    assert!(!sig.take_stale());

    // After consuming, a subsequent delayed external monitor negotiation wakes again.
    assert!(sig.record_notice(DisplayNotice::Reconfigured));
    assert!(sig.take_stale());

    // Stopping the link suppresses wakes again while still recording staleness for next start.
    sig.set_hw_running(false);
    assert!(!sig.record_notice(DisplayNotice::Wake));
    assert!(sig.take_stale());
}

#[test]
fn display_link_native_source_detaches_callback_observes_wake_and_avoids_instant_now() {
    let link_src = concat!(
        include_str!("../display_link/mod.rs"),
        include_str!("../display_link/backend.rs"),
        include_str!("../display_link/callback.rs"),
        include_str!("../display_link/slots.rs"),
        include_str!("../display_link/timing.rs"),
    );
    let rec_src = include_str!("display_link_recovery.rs");
    assert!(
        link_src.contains("link.set_output_callback(None, std::ptr::null_mut())"),
        "display_link.rs must detach the CVDisplayLink output callback before release/drop"
    );
    assert!(
        link_src.contains("detach_cv_link(&link)"),
        "display_link.rs must stop and detach CVDisplayLink unconditionally before release"
    );
    assert!(
        link_src.contains("ca.invalidate()"),
        "display_link.rs must invalidate unified CADisplayLink unconditionally before release"
    );
    for notice in [
        "NSWorkspaceScreensDidSleepNotification",
        "NSWorkspaceWillSleepNotification",
        "NSWorkspaceScreensDidWakeNotification",
        "NSWorkspaceDidWakeNotification",
        "NSApplicationDidChangeScreenParametersNotification",
        "NSWindowDidChangeScreenNotification",
    ] {
        assert!(rec_src.contains(notice), "display_link_recovery.rs must observe {notice}");
    }
    assert!(
        rec_src.contains("removeObserver:"),
        "display_link_recovery.rs must remove notification observers in Drop"
    );
    for (name, src) in [("display_link.rs", link_src), ("display_link_recovery.rs", rec_src)] {
        for forbidden in ["std::time::Instant::now", "Instant::now("] {
            assert!(!src.contains(forbidden), "{name} must not contain {forbidden}");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_wake_observer_records_sleep_wake_reconfig_coalesces_and_removes_on_drop() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSObject, NSString};

    let center_cls = AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
    // SAFETY: `NSNotificationCenter` is a Foundation class whose `+new` returns a retained instance.
    let workspace: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
    // SAFETY: same as above for the local test default center.
    let default: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
    let this_win = NSObject::new();
    let other_win = NSObject::new();
    let this_obj: &AnyObject = &this_win;
    let other_obj: &AnyObject = &other_win;
    let signal = Arc::new(WakeSignal::default());
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);

    let observer = super::DisplayWakeObserver::from_centers(
        Some(workspace.clone()),
        Some(default.clone()),
        Some(this_obj),
        Arc::clone(&signal),
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("register DisplayWakeObserver on test notification centers");

    let post = |center: &AnyObject, name: &str, object: Option<&AnyObject>| {
        let ns_name = NSString::from_str(name);
        let obj_ptr: *const AnyObject = object.map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `center` is a live local `NSNotificationCenter` owned by this test and `obj_ptr`
        // is either null or a live `NSObject` for the duration of the call.
        unsafe {
            let _: () = msg_send![
                center,
                postNotificationName: &*ns_name,
                object: obj_ptr
            ];
        }
    };

    // Stopped link: notifications mark stale without waking the event loop.
    post(&workspace, "NSWorkspaceScreensDidSleepNotification", None);
    post(&workspace, "NSWorkspaceScreensDidWakeNotification", None);
    post(&default, "NSApplicationDidChangeScreenParametersNotification", None);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(signal.take_stale());

    // Unrelated windows' screen moves are ignored; this window's move latches stale silently when stopped.
    post(&default, "NSWindowDidChangeScreenNotification", Some(other_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(!signal.take_stale());
    post(&default, "NSWindowDidChangeScreenNotification", Some(this_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(signal.take_stale());

    // Running link: sleep is silent, while a wake/reconfig burst coalesces into a single wake.
    signal.set_hw_running(true);
    post(&workspace, "NSWorkspaceWillSleepNotification", None);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(signal.take_stale());
    post(&workspace, "NSWorkspaceDidWakeNotification", None);
    post(&workspace, "NSWorkspaceScreensDidWakeNotification", None);
    post(&default, "NSApplicationDidChangeScreenParametersNotification", None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(signal.take_stale());

    // Per-window screen move while running wakes once for this window and ignores other windows.
    post(&default, "NSWindowDidChangeScreenNotification", Some(other_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!signal.take_stale());
    post(&default, "NSWindowDidChangeScreenNotification", Some(this_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert!(signal.take_stale());

    // Dropping the observer removes every token from both centers.
    drop(observer);
    post(&workspace, "NSWorkspaceScreensDidWakeNotification", None);
    post(&default, "NSApplicationDidChangeScreenParametersNotification", None);
    post(&default, "NSWindowDidChangeScreenNotification", Some(this_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert!(!signal.take_stale());
}

fn collect_link(fx: Effects<LinkEffect>) -> Vec<LinkEffect> {
    fx.into_iter().collect()
}

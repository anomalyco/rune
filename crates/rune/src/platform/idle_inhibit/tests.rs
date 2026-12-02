use super::machine::{
    Effect, Event, RefCountEffect, RefCountEvent, RefCountState, State, step, step_refcount,
};
use super::win32::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, execution_state_flags,
};
use crate::window::{WakeEvent, WindowHandle};
use crate::{App, AppSpec, Env, Runtime, Tx, WindowSpec, el};

fn effects(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn rc_effects(state: &mut RefCountState, event: RefCountEvent) -> Vec<RefCountEffect> {
    step_refcount(state, event).into_iter().collect()
}

#[test]
fn keep_awake_state_default_hidden_off_and_show_stays_idle() {
    let mut state = State::default();
    assert!(!state.requested());
    assert!(!state.is_inhibiting());
    assert!(!state.is_shown());

    assert!(effects(&mut state, Event::Shown).is_empty());
    assert_eq!(state, State::ShownIdle { requested: false });
    assert!(state.is_shown());
    assert!(!state.is_inhibiting());

    // Idempotent disable while idle emits nothing.
    assert!(effects(&mut state, Event::SetRequested(false)).is_empty());
    assert!(effects(&mut state, Event::Hidden).is_empty());
    assert_eq!(state, State::Hidden { requested: false });
}

#[test]
fn keep_awake_state_toggle_on_off_and_idempotent_while_shown() {
    let mut state = State::new(false);
    assert!(effects(&mut state, Event::Shown).is_empty());

    assert_eq!(effects(&mut state, Event::SetRequested(true)), vec![Effect::Acquire]);
    assert_eq!(state, State::Inhibiting);
    assert!(state.requested());
    assert!(state.is_inhibiting());

    // Repeated enable or redundant Shown while inhibiting is idempotent.
    assert!(effects(&mut state, Event::SetRequested(true)).is_empty());
    assert!(effects(&mut state, Event::Shown).is_empty());
    assert_eq!(state, State::Inhibiting);

    assert_eq!(effects(&mut state, Event::SetRequested(false)), vec![Effect::Release]);
    assert_eq!(state, State::ShownIdle { requested: false });
    assert!(!state.requested());
    assert!(!state.is_inhibiting());

    // Repeated disable emits no second Release.
    assert!(effects(&mut state, Event::SetRequested(false)).is_empty());
}

#[test]
fn keep_awake_state_toggle_while_hidden_acquires_on_show_and_releases_on_hide() {
    let mut state = State::new(true);
    assert!(state.requested());
    assert!(!state.is_inhibiting());

    // Toggling off and back on while hidden emits no platform effects.
    assert!(effects(&mut state, Event::SetRequested(false)).is_empty());
    assert!(!state.requested());
    assert!(effects(&mut state, Event::SetRequested(true)).is_empty());
    assert!(state.requested());

    // Showing acquires once.
    assert_eq!(effects(&mut state, Event::Shown), vec![Effect::Acquire]);
    assert!(state.is_inhibiting());

    // Hiding releases once and remembers requested = true.
    assert_eq!(effects(&mut state, Event::Hidden), vec![Effect::Release]);
    assert_eq!(state, State::Hidden { requested: true });

    // Second hide is idempotent.
    assert!(effects(&mut state, Event::Hidden).is_empty());

    // Re-showing re-acquires the hold.
    assert_eq!(effects(&mut state, Event::Shown), vec![Effect::Acquire]);
    assert_eq!(state, State::Inhibiting);
}

#[test]
fn keep_awake_state_drop_releases_active_hold_and_noop_when_inactive() {
    let mut active = State::new(true);
    assert_eq!(effects(&mut active, Event::Shown), vec![Effect::Acquire]);
    assert_eq!(effects(&mut active, Event::Drop), vec![Effect::Release]);
    assert_eq!(active, State::Hidden { requested: false });
    // Second drop emits nothing.
    assert!(effects(&mut active, Event::Drop).is_empty());

    let mut hidden_requested = State::new(true);
    assert!(effects(&mut hidden_requested, Event::Drop).is_empty());
    assert_eq!(hidden_requested, State::Hidden { requested: false });
}

#[test]
fn keep_awake_state_acquire_failure_fails_soft_without_spurious_release() {
    let mut state = State::new(true);
    assert_eq!(effects(&mut state, Event::Shown), vec![Effect::Acquire]);
    assert!(effects(&mut state, Event::AcquireFailed).is_empty());
    assert_eq!(state, State::ShownIdle { requested: true });
    assert!(state.requested());
    assert!(!state.is_inhibiting());

    // Repeated enable while already requested does not retry-spam.
    assert!(effects(&mut state, Event::SetRequested(true)).is_empty());
    // Disabling or hiding after a soft failure emits no Release.
    assert!(effects(&mut state, Event::Hidden).is_empty());
    assert_eq!(state, State::Hidden { requested: true });
    // Re-showing tries once again cleanly.
    assert_eq!(effects(&mut state, Event::Shown), vec![Effect::Acquire]);
    assert!(effects(&mut state, Event::AcquireFailed).is_empty());
    assert!(effects(&mut state, Event::SetRequested(false)).is_empty());
    assert_eq!(state, State::ShownIdle { requested: false });
    // Re-enabling after turning off tries again.
    assert_eq!(effects(&mut state, Event::SetRequested(true)), vec![Effect::Acquire]);
}

#[test]
fn keep_awake_refcount_two_windows_hold_until_last_releases() {
    let mut rc = RefCountState::Idle;
    assert_eq!(rc.count(), 0);

    // Window A enables: 0 -> 1 engages OS hold.
    assert_eq!(rc_effects(&mut rc, RefCountEvent::Acquire), vec![RefCountEffect::Engage]);
    assert_eq!(rc.count(), 1);

    // Window B enables: 1 -> 2 keeps existing OS hold without redundant Engage.
    assert!(rc_effects(&mut rc, RefCountEvent::Acquire).is_empty());
    assert_eq!(rc.count(), 2);

    // Window A closes: 2 -> 1 must NOT disengage OS hold while Window B stays awake.
    assert!(rc_effects(&mut rc, RefCountEvent::Release).is_empty());
    assert_eq!(rc.count(), 1);

    // Window B disables: 1 -> 0 disengages OS hold cleanly.
    assert_eq!(rc_effects(&mut rc, RefCountEvent::Release), vec![RefCountEffect::Disengage]);
    assert_eq!(rc, RefCountState::Idle);
    assert_eq!(rc.count(), 0);
}

#[test]
fn keep_awake_refcount_acquire_failed_rolls_back_and_spurious_release_is_noop() {
    let mut rc = RefCountState::Idle;
    assert!(rc_effects(&mut rc, RefCountEvent::Release).is_empty());
    assert!(rc_effects(&mut rc, RefCountEvent::AcquireFailed).is_empty());

    assert_eq!(rc_effects(&mut rc, RefCountEvent::Acquire), vec![RefCountEffect::Engage]);
    assert_eq!(rc.count(), 1);
    assert!(rc_effects(&mut rc, RefCountEvent::AcquireFailed).is_empty());
    assert_eq!(rc, RefCountState::Idle);

    // Next attempt engages cleanly again.
    assert_eq!(rc_effects(&mut rc, RefCountEvent::Acquire), vec![RefCountEffect::Engage]);
    assert_eq!(rc.count(), 1);
}

#[test]
fn keep_awake_win32_execution_state_flags() {
    assert_eq!(
        execution_state_flags(true),
        ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
    );
    assert_eq!(execution_state_flags(true), 0x8000_0003);
    assert_eq!(execution_state_flags(false), ES_CONTINUOUS);
    assert_eq!(execution_state_flags(false), 0x8000_0000);
}

#[cfg(target_os = "windows")]
#[test]
fn keep_awake_win32_guard_refcount_acquire_and_drop() {
    use super::win32::{Win32Guard, thread_refcount};

    assert_eq!(thread_refcount(), 0);
    let mut g1 = Win32Guard::acquire().expect("first SetThreadExecutionState hold");
    assert_eq!(thread_refcount(), 1);
    let g2 = Win32Guard::acquire().expect("second SetThreadExecutionState hold");
    assert_eq!(thread_refcount(), 2);

    // Releasing g1 drops count to 1; releasing again is idempotent.
    g1.release();
    assert_eq!(thread_refcount(), 1);
    g1.release();
    assert_eq!(thread_refcount(), 1);
    drop(g1);
    assert_eq!(thread_refcount(), 1);

    // Dropping g2 brings count back to 0 and clears SetThreadExecutionState.
    drop(g2);
    assert_eq!(thread_refcount(), 0);
}

#[test]
fn keep_awake_app_and_window_spec_builders_default_off_and_set() {
    let spec = AppSpec::new("Wall", (640.0, 480.0), || (), |_, _| el());
    let app = App::new(spec);
    assert!(!app.keep_awake);

    let app = app.keep_awake(true);
    assert!(app.keep_awake);

    let win_spec = WindowSpec::new("wall", AppSpec::new("Wall", (640.0, 480.0), || (), |_, _| el()))
        .keep_awake(true);
    assert!(win_spec.app.keep_awake);
    let win_spec = win_spec.keep_awake(false);
    assert!(!win_spec.app.keep_awake);
}

#[test]
fn keep_awake_tx_latches_merges_last_wins_and_updates_cx() {
    let mut observed = Vec::new();
    let mut rt = Runtime::new(
        (),
        |_, cx| {
            let _ = cx.keep_awake();
            el()
        },
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.core().host.keep_awake);
    assert_eq!(rt.core().host.window_keep_awake, None);

    rt.update(|_, tx| {
        tx.set_keep_awake(true);
        tx.set_keep_awake(false);
        tx.set_keep_awake(true);
    });
    assert!(rt.core().host.keep_awake);
    assert_eq!(rt.core_mut().host.window_keep_awake.take(), Some(true));
    assert_eq!(rt.core().host.window_keep_awake, None);

    let mut base = Tx::default();
    base.set_keep_awake(true);
    let mut next = Tx::default();
    next.set_keep_awake(false);
    crate::runtime::action::merge(&mut base, next);
    assert_eq!(base.cold().and_then(|c| c.keep_awake), Some(false));

    // Verify Cx::keep_awake observes host state during view build.
    let mut cx_rt = Runtime::new(
        std::rc::Rc::new(std::cell::RefCell::new(Vec::<bool>::new())),
        |log, cx| {
            log.borrow_mut().push(cx.keep_awake());
            el()
        },
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    cx_rt.frame(0.0);
    cx_rt.update(|_, tx| tx.set_keep_awake(true));
    cx_rt.frame(0.0);
    cx_rt.update(|_, tx| tx.set_keep_awake(false));
    cx_rt.frame(0.0);
    observed.extend(cx_rt.state.borrow().iter().copied());
    assert_eq!(observed, vec![false, true, false]);
}

#[test]
fn keep_awake_window_handle_queues_events_and_tracks_state() {
    let handle = WindowHandle::new("kiosk");
    assert!(!handle.keeps_awake());

    handle.set_keep_awake(true);
    assert!(handle.keeps_awake());
    handle.set_keep_awake(false);
    assert!(!handle.keeps_awake());
    handle.set_keep_awake(true);
    assert!(handle.keeps_awake());

    let events = handle.take_headless();
    assert!(matches!(
        events.as_slice(),
        [
            WakeEvent::KeepAwake(0, true),
            WakeEvent::KeepAwake(0, false),
            WakeEvent::KeepAwake(0, true),
        ]
    ));

    // Seeding after an explicit handle call does not clobber the override.
    handle.seed_keep_awake(false);
    assert!(handle.keeps_awake());

    // Fresh handle seeded with true reports true immediately.
    let seeded = WindowHandle::new("wall");
    seeded.seed_keep_awake(true);
    assert!(seeded.keeps_awake());
}

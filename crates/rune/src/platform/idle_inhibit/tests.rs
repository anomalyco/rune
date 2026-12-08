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
static WIN32_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "windows")]
#[test]
fn keep_awake_win32_guard_refcount_acquire_and_drop() {
    use super::win32::{Win32Guard, thread_refcount};

    let _serial = crate::sync::lock_unpoisoned(&WIN32_TEST_LOCK);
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

#[test]
fn keep_awake_dual_refcount_independent_overlap_and_clean_downgrade() {
    use super::KeepAwakeScope;
    use super::machine::{
        DualRefCountEffect, DualRefCountEvent, DualRefCountState, EffectiveLevel,
        step_dual_refcount,
    };

    let mut rc = DualRefCountState::new();
    let step_rc = |s: &mut DualRefCountState, ev: DualRefCountEvent| -> Vec<DualRefCountEffect> {
        step_dual_refcount(s, ev).into_iter().collect()
    };

    assert!(rc.is_idle());
    assert_eq!(rc.level(), EffectiveLevel::None);
    assert_eq!((rc.system_count(), rc.display_count()), (0, 0));

    // Acquiring only System transitions None -> System (never Display).
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::System)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::System)]
    );
    assert_eq!(rc.level(), EffectiveLevel::System);
    assert_eq!((rc.system_count(), rc.display_count()), (1, 0));

    // Second System hold increments refcount without redundant OS transition.
    assert!(step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::System)).is_empty());
    assert_eq!((rc.system_count(), rc.display_count()), (2, 0));

    // Overlapping Display hold upgrades System -> Display.
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::Display)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::Display)]
    );
    assert_eq!(rc.level(), EffectiveLevel::Display);
    assert_eq!((rc.system_count(), rc.display_count()), (2, 1));

    // Second Display hold stays at Display with no redundant transition.
    assert!(step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::Display)).is_empty());
    assert_eq!((rc.system_count(), rc.display_count()), (2, 2));

    // Releasing one System hold while Display is active leaves level at Display.
    assert!(step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::System)).is_empty());
    assert_eq!(rc.level(), EffectiveLevel::Display);
    assert_eq!((rc.system_count(), rc.display_count()), (1, 2));

    // Releasing first Display hold keeps Display active.
    assert!(step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::Display)).is_empty());
    assert_eq!(rc.level(), EffectiveLevel::Display);
    assert_eq!((rc.system_count(), rc.display_count()), (1, 1));

    // Releasing last Display hold while System remains downgrades directly to System (not None).
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::Display)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::System)]
    );
    assert_eq!(rc.level(), EffectiveLevel::System);
    assert_eq!((rc.system_count(), rc.display_count()), (1, 0));

    // Releasing last System hold clears back to None.
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::System)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::None)]
    );
    assert!(rc.is_idle());
    assert_eq!(rc.level(), EffectiveLevel::None);
}

#[test]
fn keep_awake_dual_refcount_display_first_and_failure_rollbacks() {
    use super::KeepAwakeScope;
    use super::machine::{
        DualRefCountEffect, DualRefCountEvent, DualRefCountState, EffectiveLevel,
        step_dual_refcount,
    };

    let mut rc = DualRefCountState::default();
    let step_rc = |s: &mut DualRefCountState, ev: DualRefCountEvent| -> Vec<DualRefCountEffect> {
        step_dual_refcount(s, ev).into_iter().collect()
    };

    // Spurious releases and rollbacks on Idle are no-ops.
    assert!(step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::System)).is_empty());
    assert!(step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::Display)).is_empty());
    assert!(step_rc(&mut rc, DualRefCountEvent::AcquireFailed(KeepAwakeScope::System)).is_empty());
    assert!(step_rc(&mut rc, DualRefCountEvent::AcquireFailed(KeepAwakeScope::Display)).is_empty());
    assert!(rc.is_idle());

    // Failed initial System acquire rolls back to Idle.
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::System)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::System)]
    );
    assert!(step_rc(&mut rc, DualRefCountEvent::AcquireFailed(KeepAwakeScope::System)).is_empty());
    assert!(rc.is_idle());

    // Succeed System, then fail upgrading to Display -> rolls back to System without clearing it.
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::System)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::System)]
    );
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::Display)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::Display)]
    );
    assert!(step_rc(&mut rc, DualRefCountEvent::AcquireFailed(KeepAwakeScope::Display)).is_empty());
    assert_eq!((rc.system_count(), rc.display_count()), (1, 0));
    assert_eq!(rc.level(), EffectiveLevel::System);
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::System)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::None)]
    );

    // Display-first: acquiring and releasing System underneath emits no extra transitions.
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::Display)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::Display)]
    );
    assert!(step_rc(&mut rc, DualRefCountEvent::Acquire(KeepAwakeScope::System)).is_empty());
    assert_eq!((rc.system_count(), rc.display_count()), (1, 1));
    assert!(step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::System)).is_empty());
    assert_eq!((rc.system_count(), rc.display_count()), (0, 1));
    assert_eq!(
        step_rc(&mut rc, DualRefCountEvent::Release(KeepAwakeScope::Display)),
        vec![DualRefCountEffect::SetLevel(EffectiveLevel::None)]
    );
    assert!(rc.is_idle());
}

#[test]
fn keep_awake_win32_execution_state_for_level_omits_display_on_system_only() {
    use super::machine::EffectiveLevel;
    use super::win32::execution_state_for_level;

    assert_eq!(execution_state_for_level(EffectiveLevel::None), ES_CONTINUOUS);
    assert_eq!(execution_state_for_level(EffectiveLevel::None), 0x8000_0000);

    let system = execution_state_for_level(EffectiveLevel::System);
    assert_eq!(system, ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
    assert_eq!(system, 0x8000_0001);
    assert_eq!(
        system & ES_DISPLAY_REQUIRED,
        0,
        "System-only hold must never assert ES_DISPLAY_REQUIRED"
    );

    let display = execution_state_for_level(EffectiveLevel::Display);
    assert_eq!(display, ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    assert_eq!(display, 0x8000_0003);
}

#[test]
fn keep_awake_macos_assertion_type_and_default_reason_mapping() {
    use super::KeepAwakeScope;
    use super::macos::{
        K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP,
        K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_SYSTEM_SLEEP, assertion_type, default_reason,
    };

    assert_eq!(
        assertion_type(KeepAwakeScope::System),
        "PreventUserIdleSystemSleep"
    );
    assert_eq!(
        assertion_type(KeepAwakeScope::System),
        K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_SYSTEM_SLEEP
    );
    assert_eq!(
        assertion_type(KeepAwakeScope::Display),
        "PreventUserIdleDisplaySleep"
    );
    assert_eq!(
        assertion_type(KeepAwakeScope::Display),
        K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP
    );
    assert_ne!(
        assertion_type(KeepAwakeScope::System),
        assertion_type(KeepAwakeScope::Display)
    );
    assert!(!default_reason(KeepAwakeScope::System).is_empty());
    assert!(!default_reason(KeepAwakeScope::Display).is_empty());
}

#[test]
fn keep_awake_linux_logind_and_portal_flag_mapping() {
    use super::KeepAwakeScope;
    use super::linux::{
        LOGIN1_DEST, LOGIN1_MANAGER_IFACE, LOGIN1_MODE_BLOCK, LOGIN1_PATH, LOGIN1_WHAT_SLEEP,
        PORTAL_INHIBIT_IDLE, PORTAL_INHIBIT_IFACE, PORTAL_INHIBIT_LOGOUT, PORTAL_INHIBIT_SUSPEND,
        PORTAL_INHIBIT_USER_SWITCH, PORTAL_REQUEST_IFACE, logind_inhibit_what, normalize_app_name,
        normalize_reason, portal_inhibit_flags,
    };

    assert_eq!(LOGIN1_DEST, "org.freedesktop.login1");
    assert_eq!(LOGIN1_PATH, "/org/freedesktop/login1");
    assert_eq!(LOGIN1_MANAGER_IFACE, "org.freedesktop.login1.Manager");
    assert_eq!(LOGIN1_WHAT_SLEEP, "sleep");
    assert_eq!(LOGIN1_MODE_BLOCK, "block");
    assert_eq!(PORTAL_INHIBIT_IFACE, "org.freedesktop.portal.Inhibit");
    assert_eq!(PORTAL_REQUEST_IFACE, "org.freedesktop.portal.Request");

    assert_eq!(logind_inhibit_what(KeepAwakeScope::System), Some("sleep"));
    assert_eq!(logind_inhibit_what(KeepAwakeScope::Display), None);

    // System-only portal flag must only inhibit suspend (4), never idle/display (8), logout, or switch.
    let sys_flags = portal_inhibit_flags(KeepAwakeScope::System);
    assert_eq!(sys_flags, PORTAL_INHIBIT_SUSPEND);
    assert_eq!(sys_flags, 4);
    assert_eq!(sys_flags & PORTAL_INHIBIT_IDLE, 0);
    assert_eq!(sys_flags & PORTAL_INHIBIT_LOGOUT, 0);
    assert_eq!(sys_flags & PORTAL_INHIBIT_USER_SWITCH, 0);

    let disp_flags = portal_inhibit_flags(KeepAwakeScope::Display);
    assert_eq!(disp_flags, PORTAL_INHIBIT_SUSPEND | PORTAL_INHIBIT_IDLE);
    assert_eq!(disp_flags, 12);

    assert_eq!(normalize_app_name(""), "rune");
    assert_eq!(normalize_app_name("   "), "rune");
    assert_eq!(normalize_app_name(" com.example.app "), "com.example.app");

    assert_eq!(normalize_reason(KeepAwakeScope::System, ""), "Keeping system awake");
    assert_eq!(normalize_reason(KeepAwakeScope::System, "  "), "Keeping system awake");
    assert_eq!(normalize_reason(KeepAwakeScope::Display, ""), "Keeping display awake");
    assert_eq!(normalize_reason(KeepAwakeScope::System, " Building "), "Building");
}

#[test]
fn keep_awake_guard_traits_error_display_and_core_type_sizes() {
    use super::{KeepAwakeError, KeepAwakeGuard, KeepAwakeScope, keep_awake_supported};

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<KeepAwakeGuard>();
    assert_send_sync::<KeepAwakeScope>();
    assert_send_sync::<KeepAwakeError>();

    assert_eq!(std::mem::size_of::<crate::El>(), 192);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    let unsupported = KeepAwakeError::Unsupported("no backend".into());
    assert!(unsupported.to_string().contains("no backend"));
    let failed = KeepAwakeError::Failed("power manager error".into());
    assert!(failed.to_string().contains("power manager error"));

    let expected_supported = cfg!(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "dbus"),
    ));
    assert_eq!(keep_awake_supported(KeepAwakeScope::System), expected_supported);
    assert_eq!(keep_awake_supported(KeepAwakeScope::Display), expected_supported);
}

#[cfg(target_os = "windows")]
#[test]
fn keep_awake_win32_system_and_display_overlap_downgrade_and_cross_thread_drop() {
    use super::{KeepAwakeGuard, KeepAwakeScope};
    use super::win32::{Win32Guard, active_counts};

    let _serial = crate::sync::lock_unpoisoned(&WIN32_TEST_LOCK);
    assert_eq!(active_counts(), (0, 0));

    let mut sys = KeepAwakeGuard::system("Background build").expect("acquire system hold");
    assert_eq!(sys.scope(), KeepAwakeScope::System);
    assert!(sys.is_active());
    assert_eq!(active_counts(), (1, 0));

    // Window-scoped display hold shares the same worker & independent display refcount.
    let win_disp = Win32Guard::acquire().expect("acquire window display hold");
    assert_eq!(active_counts(), (1, 1));

    let standalone_disp =
        KeepAwakeGuard::display("Presenting").expect("acquire standalone display hold");
    assert_eq!(standalone_disp.scope(), KeepAwakeScope::Display);
    assert_eq!(active_counts(), (1, 2));

    // Drop window display hold (simulates Event::Hidden); display still 1, system still 1.
    drop(win_disp);
    assert_eq!(active_counts(), (1, 1));

    // Drop standalone display hold from another thread -> downgrades cleanly to (1, 0).
    std::thread::spawn(move || drop(standalone_disp))
        .join()
        .expect("drop thread must not panic");
    assert_eq!(active_counts(), (1, 0));
    assert!(sys.is_active());

    // Explicit release is idempotent and clears back to (0, 0).
    sys.release();
    assert!(!sys.is_active());
    assert_eq!(active_counts(), (0, 0));
    sys.release();
    assert_eq!(active_counts(), (0, 0));
}

#[cfg(target_os = "macos")]
static MAC_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "macos")]
#[test]
fn keep_awake_macos_system_and_display_overlap_downgrade_and_cross_thread_drop() {
    use super::{KeepAwakeGuard, KeepAwakeScope};
    use super::macos::{MacGuard, active_counts};

    let _serial = crate::sync::lock_unpoisoned(&MAC_TEST_LOCK);
    assert_eq!(active_counts(), (0, 0));

    let mut sys = KeepAwakeGuard::system("Background indexing").expect("acquire system assertion");
    assert_eq!(sys.scope(), KeepAwakeScope::System);
    assert!(sys.is_active());
    assert_eq!(active_counts(), (1, 0));

    let win_disp = MacGuard::acquire("Window keep awake").expect("acquire window display assertion");
    assert_eq!(active_counts(), (1, 1));

    let standalone_disp =
        KeepAwakeGuard::display("Slide show").expect("acquire standalone display assertion");
    assert_eq!(standalone_disp.scope(), KeepAwakeScope::Display);
    assert_eq!(active_counts(), (1, 2));

    drop(win_disp);
    assert_eq!(active_counts(), (1, 1));

    // Release Display from another thread -> System assertion stays active.
    std::thread::spawn(move || drop(standalone_disp))
        .join()
        .expect("drop thread must not panic");
    assert_eq!(active_counts(), (1, 0));
    assert!(sys.is_active());

    sys.release();
    assert!(!sys.is_active());
    assert_eq!(active_counts(), (0, 0));
    sys.release();
    assert_eq!(active_counts(), (0, 0));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
static LINUX_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn keep_awake_linux_system_and_display_refcounts_are_independent() {
    use super::{KeepAwakeGuard, KeepAwakeScope};
    use super::linux::active_counts;

    let _serial = crate::sync::lock_unpoisoned(&LINUX_TEST_LOCK);
    assert_eq!(active_counts(), (0, 0));

    let mut sys1 = KeepAwakeGuard::system("Background job 1").expect("acquire system hold 1");
    assert_eq!(sys1.scope(), KeepAwakeScope::System);
    assert!(sys1.is_active());
    assert_eq!(active_counts(), (1, 0));

    let sys2 = KeepAwakeGuard::system("Background job 2").expect("acquire system hold 2");
    assert_eq!(active_counts(), (2, 0));

    let disp = KeepAwakeGuard::display("Kiosk view").expect("acquire display hold");
    assert_eq!(disp.scope(), KeepAwakeScope::Display);
    assert_eq!(active_counts(), (2, 1));

    drop(disp);
    assert_eq!(active_counts(), (2, 0));

    sys1.release();
    assert!(!sys1.is_active());
    assert_eq!(active_counts(), (1, 0));
    sys1.release();
    assert_eq!(active_counts(), (1, 0));

    std::thread::spawn(move || drop(sys2))
        .join()
        .expect("drop thread must not panic");
    assert_eq!(active_counts(), (0, 0));
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[test]
fn keep_awake_linux_without_dbus_returns_unsupported() {
    use super::{KeepAwakeError, KeepAwakeGuard, KeepAwakeScope, keep_awake_supported};

    assert!(!keep_awake_supported(KeepAwakeScope::System));
    assert!(!keep_awake_supported(KeepAwakeScope::Display));
    assert!(matches!(
        KeepAwakeGuard::system("build"),
        Err(KeepAwakeError::Unsupported(_))
    ));
    assert!(matches!(
        KeepAwakeGuard::display("kiosk"),
        Err(KeepAwakeError::Unsupported(_))
    ));
}

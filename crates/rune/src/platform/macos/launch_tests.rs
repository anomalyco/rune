use super::*;

const TASK_UNSPECIFIED: i32 = 0;
const TASK_BACKGROUND_APPLICATION: i32 = 2;

/// Serializes tests that mutate process-wide Mach task role or `RAISED_FROM`.
static ROLE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Only an app Launch Services started and the system hasn't placed asks for the foreground
/// role: a child process (no role), an app already placed, and a launch that stays in the
/// background keep theirs.
#[test]
fn only_an_unplaced_app_that_comes_to_the_front_raises_its_role() {
    assert!(raises(Some(TASK_DEFAULT_APPLICATION), true));
    assert!(!raises(Some(TASK_DEFAULT_APPLICATION), false));
    assert!(!raises(Some(TASK_UNSPECIFIED), true));
    assert!(!raises(Some(TASK_BACKGROUND_APPLICATION), true));
    assert!(!raises(Some(TASK_FOREGROUND_APPLICATION), true));
    assert!(!raises(None, true));
}

/// The raised role goes back only when the app isn't the active one after its launch and the
/// role is still the one Rune set: an active app keeps it, and a role the system has set since
/// (the app left the front) is the system's.
#[test]
fn the_role_goes_back_when_the_app_is_not_active_after_the_launch() {
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, false, Some(TASK_FOREGROUND_APPLICATION)), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, true, Some(TASK_FOREGROUND_APPLICATION)), None);
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, false, Some(TASK_BACKGROUND_APPLICATION)), None);
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, false, None), None);
}

/// macOS answers a task about its own role and lets it move between the roles of an app (the
/// public `task_policy_get` / `task_policy_set` with `TASK_CATEGORY_POLICY`): default, the
/// foreground, and default again, which is the way `begin` and `settle` go. It refuses "no
/// role" (a test process's own), so the role is never raised from anything but default.
#[test]
fn a_task_reads_and_sets_its_own_role() {
    let _lock = ROLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert!(role().is_some());
    assert!(set_role(TASK_DEFAULT_APPLICATION));
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert!(set_role(TASK_FOREGROUND_APPLICATION));
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert!(set_role(TASK_DEFAULT_APPLICATION));
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert!(!set_role(TASK_UNSPECIFIED));
}

/// A test process never took the role, so a loop turn has nothing to give back.
#[test]
fn settle_does_nothing_when_no_role_was_raised() {
    let _lock = ROLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev_role = RAISED_FROM.swap(UNRAISED, Ordering::AcqRel);
    let prev_qos = RAISED_QOS_FROM.swap(UNRAISED_QOS, Ordering::AcqRel);
    let (prev_state, prev_windows) = {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        (
            std::mem::replace(&mut coord.state, LaunchRoleState::Unraised),
            std::mem::take(&mut coord.active_windows),
        )
    };
    let prev_pending = ROLE_PENDING.swap(false, Ordering::AcqRel);
    settle();
    assert_eq!(RAISED_FROM.load(Ordering::Relaxed), UNRAISED);
    assert_eq!(RAISED_QOS_FROM.load(Ordering::Relaxed), UNRAISED_QOS);
    assert!(!ROLE_PENDING.load(Ordering::Relaxed));
    RAISED_FROM.store(prev_role, Ordering::Release);
    RAISED_QOS_FROM.store(prev_qos, Ordering::Release);
    {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        coord.state = prev_state;
        coord.active_windows = prev_windows;
    }
    ROLE_PENDING.store(prev_pending, Ordering::Release);
}

crate::testing::register_main_thread_tests!(
    begin_promotes_main_thread_foreground_when_parallel_launch_is_disabled
        => begin_promotes_main_thread_foreground_when_parallel_launch_is_disabled_on_main,
);

/// Even when `should_parallel_launch` is `false` (the default on macOS), `launch::begin`
/// validates the session first, promotes bundled activating launches synchronously on the real
/// main thread (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE`) with zero
/// off-thread AppKit/SkyLight warm-up, and restores both task role and main-thread QoS on
/// inactive demotion.
#[test]
fn begin_promotes_main_thread_foreground_when_parallel_launch_is_disabled() {
    crate::testing::on_main();
}

fn begin_promotes_main_thread_foreground_when_parallel_launch_is_disabled_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    struct Restore {
        role: Option<i32>,
        qos: Option<(u32, i32)>,
        raised_role: i32,
        raised_qos: u32,
        raised_rel: i32,
        role_state: LaunchRoleState,
        active_windows: Vec<u64>,
        role_pending: bool,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            RAISED_FROM.store(self.raised_role, Ordering::Release);
            RAISED_QOS_REL.store(self.raised_rel, Ordering::Relaxed);
            RAISED_QOS_FROM.store(self.raised_qos, Ordering::Release);
            {
                let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
                coord.state = self.role_state;
                coord.active_windows = std::mem::take(&mut self.active_windows);
            }
            ROLE_PENDING.store(self.role_pending, Ordering::Release);
            if let Some(prev) = self.role {
                set_role(prev);
            }
            if let Some((qos, rel)) = self.qos {
                if qos != 0 {
                    set_thread_qos(qos, rel.clamp(-15, 0));
                }
            }
        }
    }

    let _lock = ROLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (prev_state, prev_windows) = {
        let mut coord = ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner());
        (
            std::mem::replace(&mut coord.state, LaunchRoleState::Unraised),
            std::mem::take(&mut coord.active_windows),
        )
    };
    let _restore = Restore {
        role: role(),
        qos: current_thread_qos(),
        raised_role: RAISED_FROM.swap(UNRAISED, Ordering::AcqRel),
        raised_qos: RAISED_QOS_FROM.swap(UNRAISED_QOS, Ordering::AcqRel),
        raised_rel: RAISED_QOS_REL.load(Ordering::Relaxed),
        role_state: prev_state,
        active_windows: prev_windows,
        role_pending: ROLE_PENDING.swap(false, Ordering::AcqRel),
    };

    assert!(!crate::platform::macos::launch_policy::should_parallel_launch(true, false, false));
    assert!(!crate::platform::macos::launch_policy::should_parallel_launch_for(true, false, false, true));

    assert!(set_role(TASK_DEFAULT_APPLICATION));
    assert!(set_thread_qos(QOS_CLASS_DEFAULT, 0));

    // Non-graphic session (e.g. headless SSH): falls back to `check_session` and rejects if
    // WindowServer is unreachable, leaving task role and main-thread QoS untouched.
    let mut checks = 0usize;
    let err = begin_with(
        true,
        true,
        true,
        false,
        false,
        false,
        || {
            checks += 1;
            false
        },
        promote_foreground,
    );
    assert!(err.is_err(), "missing window server session must fail");
    assert_eq!(checks, 1, "non-graphic session must probe WindowServer");
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_DEFAULT));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), UNRAISED);
    assert_eq!(RAISED_QOS_FROM.load(Ordering::Acquire), UNRAISED_QOS);

    // Inactive launches (bundled or bare) and non-graphic sessions leave scheduling untouched;
    // graphic sessions skip the synchronous `CGSessionCopyCurrentDictionary` probe.
    for (bundled, active_launch, graphic) in [(false, false, true), (true, false, true), (true, true, false)] {
        let mut probed = 0usize;
        let beside = begin_with(
            bundled,
            active_launch,
            true,
            false,
            false,
            graphic,
            || {
                probed += 1;
                true
            },
            promote_foreground,
        )
        .expect("valid session should succeed");
        assert!(beside.session.is_none());
        assert_eq!(
            probed,
            usize::from(!graphic),
            "only non-graphic sessions should pay the WindowServer RPC (graphic={graphic})"
        );
        assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
        assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_DEFAULT));
        assert_eq!(RAISED_FROM.load(Ordering::Acquire), UNRAISED);
        assert_eq!(RAISED_QOS_FROM.load(Ordering::Acquire), UNRAISED_QOS);
    }

    // Early `promote_launch_qos_with` + `begin_with` sharing one `Once`: promotes once on the
    // main thread, skips the SkyLight session RPC when `graphic == true`, and stays idempotent.
    let shared_once = std::sync::Once::new();
    // Non-graphic / inactive env / off-main calls are safe no-ops and do not consume `Once`.
    promote_launch_qos_with(true, false, false, &shared_once);
    promote_launch_qos_with(false, false, false, &shared_once);
    promote_launch_qos_with(true, true, true, &shared_once);
    promote_launch_qos_with(false, true, true, &shared_once);
    std::thread::spawn(|| {
        let worker_once = std::sync::Once::new();
        promote_launch_qos_with(true, true, false, &worker_once);
        assert!(!worker_once.is_completed(), "off-main promote_launch_qos must no-op");
    })
    .join()
    .expect("off-main thread should not panic");
    assert!(!shared_once.is_completed());
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_DEFAULT));

    promote_launch_qos_with(true, true, false, &shared_once);
    assert!(shared_once.is_completed());
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_USER_INTERACTIVE));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), TASK_DEFAULT_APPLICATION);
    assert_eq!(RAISED_QOS_FROM.load(Ordering::Acquire), QOS_CLASS_DEFAULT);

    // Follow-up `begin_with` sharing the same `Once` skips both `check_session` and re-promotion.
    let mut probed = 0usize;
    let beside = begin_with(
        true,
        true,
        true,
        false,
        false,
        true,
        || {
            probed += 1;
            true
        },
        || promote_foreground_once_with(&shared_once),
    )
    .expect("bundled activating launch in graphic session should succeed");
    assert!(beside.session.is_none(), "plain launch must not spawn off-thread warm-up");
    assert_eq!(probed, 0, "graphic audit session must skip CGSessionCopyCurrentDictionary RPC");
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_USER_INTERACTIVE));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), TASK_DEFAULT_APPLICATION);
    assert_eq!(RAISED_QOS_FROM.load(Ordering::Acquire), QOS_CLASS_DEFAULT);

    // Active unfocused windows (multi-window) defer demotion past PostLaunchCheck until the last
    // active window rests or closes, revalidated synchronously on the main thread.
    set_window_active(1, true);
    set_window_active(2, true);
    let eff: Vec<_> = step_role_state(LaunchRoleEvent::LaunchFinished).into_iter().collect();
    assert_eq!(eff, vec![LaunchRoleEffect::ArmPostLaunchCheck]);
    finish_post_launch_check_with(false, false);
    assert_eq!(
        ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner()).state,
        LaunchRoleState::DeferredUntilRest
    );
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_USER_INTERACTIVE));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), TASK_DEFAULT_APPLICATION);
    assert_eq!(RAISED_QOS_FROM.load(Ordering::Acquire), QOS_CLASS_DEFAULT);

    // Window 1 resting while Window 2 is still active keeps P-core QoS raised.
    set_window_active(1, false);
    finish_idle_rest_with(false, false);
    assert_eq!(
        ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner()).state,
        LaunchRoleState::DeferredUntilRest
    );
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_USER_INTERACTIVE));

    // Once the last active window (Window 2) stops and enters IdleRest while inactive, restore
    // both Mach task role and main-thread QoS synchronously on the main thread.
    set_window_active(2, false);
    finish_idle_rest_with(false, false);
    assert_eq!(
        ROLE_COORD.lock().unwrap_or_else(|e| e.into_inner()).state,
        LaunchRoleState::Demoted
    );
    assert!(!ROLE_PENDING.load(Ordering::Acquire));
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_DEFAULT));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), UNRAISED);
    assert_eq!(RAISED_QOS_FROM.load(Ordering::Acquire), UNRAISED_QOS);

    // Direct `demote_after_launch` helper still restores both task role and main-thread QoS.
    promote_foreground();
    let from_role = RAISED_FROM.swap(UNRAISED, Ordering::AcqRel);
    let from_qos = RAISED_QOS_FROM.swap(UNRAISED_QOS, Ordering::AcqRel);
    let from_rel = RAISED_QOS_REL.load(Ordering::Relaxed);
    let mut restored_qos = false;
    demote_after_launch(from_role, from_qos, from_rel, false, |qos, rel| {
        restored_qos = restore_thread_qos_if_raised(qos, rel);
    });
    assert!(restored_qos, "demotion must restore main-thread QoS");
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(current_thread_qos().map(|(c, _)| c), Some(QOS_CLASS_DEFAULT));
}

/// AppKit reads the default before it looks for saved window state: once the launch has
/// registered it, the app's defaults answer yes, and a window server session isn't needed to ask.
#[test]
fn the_launch_ignores_appkits_saved_windows() {
    use rune_objc::NSString;
    use rune_objc::foundation::NSUserDefaults;
    ignore_saved_windows();
    assert!(NSUserDefaults::standard_user_defaults().bool_for_key(&NSString::from_str(IGNORE_SAVED_WINDOWS)));
}

/// Registering `NSApplicationUpdateCycleEnabled` as `false` keeps AppKit from capping main-thread
/// display links and input delivery to a slower main display, while staying in the registration
/// domain so an explicit user or launch-argument override still wins.
#[test]
fn the_launch_disables_appkits_update_cycle_by_default() {
    use rune_objc::NSString;
    use rune_objc::foundation::NSUserDefaults;
    let key = NSString::from_str(UPDATE_CYCLE_ENABLED);
    take_events_at_once();
    let defaults = NSUserDefaults::standard_user_defaults();
    assert!(defaults.object_for_key(&key).is_some());
    assert!(!defaults.bool_for_key(&key));
}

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
    let prev = RAISED_FROM.swap(UNRAISED, Ordering::AcqRel);
    settle();
    assert_eq!(RAISED_FROM.load(Ordering::Relaxed), UNRAISED);
    RAISED_FROM.store(prev, Ordering::Release);
}

/// Even when `should_parallel_launch` is `false` (the default on macOS), `launch::begin`
/// promotes bundled activating launches synchronously on the main thread
/// (`TASK_FOREGROUND_APPLICATION` + `QOS_CLASS_USER_INTERACTIVE`) with zero off-thread
/// AppKit/SkyLight warm-up, while leaving bare and inactive launches untouched.
#[test]
fn begin_promotes_main_thread_foreground_when_parallel_launch_is_disabled() {
    unsafe extern "C" {
        fn pthread_get_qos_class_np(
            pthread: libc::pthread_t,
            qos_class: *mut u32,
            relative_priority: *mut i32,
        ) -> i32;
    }
    struct Restore {
        role: Option<i32>,
        raised: i32,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            RAISED_FROM.store(self.raised, Ordering::Release);
            if let Some(prev) = self.role {
                let _ = set_role(prev);
            }
        }
    }

    let _lock = ROLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = Restore {
        role: role(),
        raised: RAISED_FROM.swap(UNRAISED, Ordering::AcqRel),
    };

    assert!(!crate::platform::macos::launch_policy::should_parallel_launch(true, false, false));
    assert!(!crate::platform::macos::launch_policy::should_parallel_launch_for(true, false, false, true));

    // Bare executable and inactive launches stay in TASK_DEFAULT_APPLICATION with RAISED_FROM untouched.
    assert!(set_role(TASK_DEFAULT_APPLICATION));
    let _ = begin_with(false, true, true, false, false);
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), UNRAISED);

    let _ = begin_with(true, false, true, false, false);
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), UNRAISED);

    // Bundled activating launch with parallel warm-up disabled: promotes synchronously on this
    // thread and spawns no off-thread warm-up (`session` is `None`).
    let res = begin_with(true, true, true, false, false);
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert_eq!(RAISED_FROM.load(Ordering::Acquire), TASK_DEFAULT_APPLICATION);
    if let Ok(beside) = res {
        assert!(beside.session.is_none(), "plain launch must not spawn off-thread warm-up");
    }

    let (mut qos, mut rel_prio) = (0u32, 0i32);
    // SAFETY: queries the calling thread's own QoS class with valid out pointers.
    let rc = unsafe { pthread_get_qos_class_np(libc::pthread_self(), &mut qos, &mut rel_prio) };
    assert_eq!(rc, 0);
    assert_eq!(qos, QOS_CLASS_USER_INTERACTIVE);
}

/// AppKit reads the default before it looks for saved window state: once the launch has
/// registered it, the app's defaults answer yes, and a window server session isn't needed to ask.
#[test]
fn the_launch_ignores_appkits_saved_windows() {
    use objc2_foundation::{NSString, NSUserDefaults};
    ignore_saved_windows();
    assert!(NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(IGNORE_SAVED_WINDOWS)));
}

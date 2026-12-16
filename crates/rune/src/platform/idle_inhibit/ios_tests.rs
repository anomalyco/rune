//! Host-runnable unit tests for the iOS `UIApplication.idleTimerDisabled` backend.

use std::cell::RefCell;
use std::rc::Rc;

use super::{
    Controller, IdleTimerBackend, IdleTimerOps, LifecycleSignal, PauseOriginTracker,
    SharedIdleTimer,
};

#[derive(Debug)]
struct FakeBackend {
    value: bool,
    reads: usize,
    writes: Vec<bool>,
    fail_read: Option<&'static str>,
    fail_write: Option<&'static str>,
}

impl FakeBackend {
    fn new(initial: bool) -> Self {
        Self {
            value: initial,
            reads: 0,
            writes: Vec::new(),
            fail_read: None,
            fail_write: None,
        }
    }
}

impl IdleTimerBackend for FakeBackend {
    fn is_idle_timer_disabled(&mut self) -> Result<bool, &'static str> {
        self.reads += 1;
        if let Some(err) = self.fail_read {
            return Err(err);
        }
        Ok(self.value)
    }

    fn set_idle_timer_disabled(&mut self, disabled: bool) -> Result<(), &'static str> {
        self.writes.push(disabled);
        if let Some(err) = self.fail_write {
            return Err(err);
        }
        self.value = disabled;
        Ok(())
    }
}

struct SharedFixture {
    shared: SharedIdleTimer,
    backend: FakeBackend,
    acquire_calls: usize,
    release_calls: usize,
}

impl SharedFixture {
    fn new(initial_disabled: bool) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            shared: SharedIdleTimer::new(),
            backend: FakeBackend::new(initial_disabled),
            acquire_calls: 0,
            release_calls: 0,
        }))
    }
}

struct SharedOps(Rc<RefCell<SharedFixture>>);

impl IdleTimerOps for SharedOps {
    fn acquire(&mut self) -> Result<(), &'static str> {
        let mut fixture = self.0.borrow_mut();
        fixture.acquire_calls += 1;
        let SharedFixture { shared, backend, .. } = &mut *fixture;
        shared.acquire(backend)
    }

    fn release(&mut self) {
        let mut fixture = self.0.borrow_mut();
        fixture.release_calls += 1;
        let SharedFixture { shared, backend, .. } = &mut *fixture;
        shared.release(backend);
    }
}

#[test]
fn shared_refcount_captures_false_baseline_and_restores_on_last_release() {
    let mut shared = SharedIdleTimer::new();
    let mut backend = FakeBackend::new(false);

    assert_eq!(shared.count(), 0);
    assert_eq!(shared.baseline(), None);

    // Spurious release at 0 is a no-op.
    shared.release(&mut backend);
    assert_eq!(backend.reads, 0);
    assert!(backend.writes.is_empty());

    // 0 -> 1 captures false baseline and enables idleTimerDisabled.
    assert_eq!(shared.acquire(&mut backend), Ok(()));
    assert_eq!(shared.count(), 1);
    assert_eq!(shared.baseline(), Some(false));
    assert_eq!(backend.reads, 1);
    assert_eq!(backend.writes, vec![true]);
    assert!(backend.value);

    // 1 -> 2 does not re-read, overwrite baseline, or emit duplicate writes.
    assert_eq!(shared.acquire(&mut backend), Ok(()));
    assert_eq!(shared.count(), 2);
    assert_eq!(shared.baseline(), Some(false));
    assert_eq!(backend.reads, 1);
    assert_eq!(backend.writes, vec![true]);

    // 2 -> 1 stays enabled with no backend write.
    shared.release(&mut backend);
    assert_eq!(shared.count(), 1);
    assert_eq!(shared.baseline(), Some(false));
    assert_eq!(backend.writes, vec![true]);
    assert!(backend.value);

    // 1 -> 0 restores exact captured false baseline and clears stored baseline.
    shared.release(&mut backend);
    assert_eq!(shared.count(), 0);
    assert_eq!(shared.baseline(), None);
    assert_eq!(backend.reads, 1);
    assert_eq!(backend.writes, vec![true, false]);
    assert!(!backend.value);
}

#[test]
fn shared_refcount_preserves_host_true_baseline_across_nested_holds_and_cycles() {
    let mut shared = SharedIdleTimer::new();
    let mut backend = FakeBackend::new(true);

    // 0 -> 1 captures true baseline.
    assert_eq!(shared.acquire(&mut backend), Ok(()));
    assert_eq!(shared.count(), 1);
    assert_eq!(shared.baseline(), Some(true));
    assert_eq!(backend.reads, 1);
    assert_eq!(backend.writes, vec![true]);

    // Even if the underlying flag flipped externally, 1 -> 2 must not overwrite the baseline.
    backend.value = false;
    assert_eq!(shared.acquire(&mut backend), Ok(()));
    assert_eq!(shared.count(), 2);
    assert_eq!(shared.baseline(), Some(true));
    assert_eq!(backend.reads, 1);
    assert_eq!(backend.writes, vec![true]);

    // 2 -> 1 stays active; 1 -> 0 restores the captured true baseline.
    shared.release(&mut backend);
    assert_eq!(backend.writes, vec![true]);
    shared.release(&mut backend);
    assert_eq!(shared.count(), 0);
    assert_eq!(shared.baseline(), None);
    assert_eq!(backend.writes, vec![true, true]);
    assert!(backend.value);

    // After the host turns idleTimerDisabled off, a new 0 -> 1 cycle captures false.
    backend.value = false;
    assert_eq!(shared.acquire(&mut backend), Ok(()));
    assert_eq!(shared.baseline(), Some(false));
    shared.release(&mut backend);
    assert_eq!(shared.baseline(), None);
    assert!(!backend.value);
    assert_eq!(backend.reads, 2);
    assert_eq!(backend.writes, vec![true, true, true, false]);
}

#[test]
fn shared_refcount_acquire_failure_rolls_back_without_baseline() {
    let mut shared = SharedIdleTimer::new();
    let mut backend = FakeBackend::new(true);
    backend.fail_read = Some("off main thread");

    assert_eq!(shared.acquire(&mut backend), Err("off main thread"));
    assert_eq!(shared.count(), 0);
    assert_eq!(shared.baseline(), None);
    assert_eq!(backend.reads, 1);
    assert!(backend.writes.is_empty());

    // Read succeeds, write fails: still rolls back refcount and leaves baseline unset.
    backend.fail_read = None;
    backend.fail_write = Some("sharedApplication nil");
    assert_eq!(shared.acquire(&mut backend), Err("sharedApplication nil"));
    assert_eq!(shared.count(), 0);
    assert_eq!(shared.baseline(), None);
    assert_eq!(backend.reads, 2);
    assert_eq!(backend.writes, vec![true]);

    // Recovery on the next 0 -> 1 works cleanly and restores true on 1 -> 0.
    backend.fail_write = None;
    assert_eq!(shared.acquire(&mut backend), Ok(()));
    assert_eq!(shared.count(), 1);
    assert_eq!(shared.baseline(), Some(true));
    shared.release(&mut backend);
    assert_eq!(shared.count(), 0);
    assert_eq!(shared.baseline(), None);
    assert!(backend.value);
}

#[test]
fn controller_set_keep_awake_is_idempotent_while_active() {
    let fixture = SharedFixture::new(false);
    let mut view = Controller::new(false, SharedOps(Rc::clone(&fixture)));

    view.set_visible(true);
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 0);
    assert_eq!(fixture.borrow().backend.reads, 0);
    assert!(fixture.borrow().backend.writes.is_empty());

    view.set_requested(true);
    assert!(view.requested());
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);
    assert_eq!(fixture.borrow().backend.writes, vec![true]);

    // Repeated enables and redundant visibility/active updates emit no backend calls.
    view.set_requested(true);
    view.set_visible(true);
    view.set_active(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);
    assert_eq!(fixture.borrow().release_calls, 0);
    assert_eq!(fixture.borrow().backend.reads, 1);
    assert_eq!(fixture.borrow().backend.writes, vec![true]);

    // Disable once; repeated disables are no-ops.
    view.set_requested(false);
    view.set_requested(false);
    assert!(!view.requested());
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().release_calls, 1);
    assert_eq!(fixture.borrow().backend.writes, vec![true, false]);
    assert!(!fixture.borrow().backend.value);
}

#[test]
fn controller_handles_background_foreground_and_active_lifecycle_transitions() {
    let fixture = SharedFixture::new(false);
    let mut view = Controller::new(true, SharedOps(Rc::clone(&fixture)));

    // App::keep_awake(true) waits until the view becomes visible.
    assert!(view.requested());
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 0);

    view.set_visible(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().backend.writes, vec![true]);

    // Standard UIKit backgrounding: ResignActive -> Backgrounded -> Foregrounded -> BecomeActive.
    view.set_active(false);
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().backend.writes, vec![true, false]);

    view.set_visible(false);
    assert_eq!(fixture.borrow().release_calls, 1);

    // Foregrounded alone waits for BecomeActive because ResignActive previously fired.
    view.set_visible(true);
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);

    view.set_active(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 2);
    assert_eq!(fixture.borrow().backend.writes, vec![true, false, true]);

    // Transient deactivation (Control Center / app switcher / alert) suspends and resumes.
    view.set_active(false);
    assert!(!view.is_inhibiting());
    view.set_active(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 3);
    assert_eq!(fixture.borrow().release_calls, 2);

    // Embedded RuneViewController pause/resume (Backgrounded -> Foregrounded, no ResignActive).
    view.set_visible(false);
    assert!(!view.is_inhibiting());
    view.set_visible(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 4);
    assert_eq!(fixture.borrow().release_calls, 3);

    // Disabling while backgrounded keeps the timer unlocked on foreground; re-enabling acquires.
    view.set_visible(false);
    view.set_requested(false);
    view.set_visible(true);
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 4);

    view.set_visible(false);
    view.set_requested(true);
    assert!(!view.is_inhibiting());
    view.set_visible(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 5);
    assert!(fixture.borrow().backend.value);
}

#[test]
fn multi_view_refcount_suspend_resume_release_and_drop() {
    for host_baseline in [false, true] {
        let fixture = SharedFixture::new(host_baseline);
        let mut view_a = Controller::new(false, SharedOps(Rc::clone(&fixture)));
        let mut view_b = Controller::new(false, SharedOps(Rc::clone(&fixture)));

        view_a.set_visible(true);
        view_b.set_visible(true);

        // view_a acquires 0 -> 1.
        view_a.set_requested(true);
        assert_eq!(fixture.borrow().shared.count(), 1);
        assert_eq!(fixture.borrow().shared.baseline(), Some(host_baseline));
        assert_eq!(fixture.borrow().backend.writes, vec![true]);

        // view_b acquires 1 -> 2 without duplicate backend writes.
        view_b.set_requested(true);
        assert_eq!(fixture.borrow().shared.count(), 2);
        assert_eq!(fixture.borrow().backend.writes, vec![true]);

        // view_a backgrounds -> 2 -> 1; idleTimerDisabled remains engaged.
        view_a.set_visible(false);
        assert_eq!(fixture.borrow().shared.count(), 1);
        assert_eq!(fixture.borrow().backend.writes, vec![true]);
        assert!(fixture.borrow().backend.value);

        // view_b drops while inhibiting -> 1 -> 0; exact host baseline is restored.
        drop(view_b);
        assert_eq!(fixture.borrow().shared.count(), 0);
        assert_eq!(fixture.borrow().shared.baseline(), None);
        assert_eq!(fixture.borrow().backend.writes, vec![true, host_baseline]);
        assert_eq!(fixture.borrow().backend.value, host_baseline);

        // view_a returns to foreground -> 0 -> 1 re-acquires cleanly.
        view_a.set_visible(true);
        assert_eq!(fixture.borrow().shared.count(), 1);
        assert_eq!(fixture.borrow().backend.writes, vec![true, host_baseline, true]);

        // Explicit release (detach/terminate) restores baseline while keeping requested = true.
        view_a.release();
        assert!(view_a.requested());
        assert!(!view_a.is_inhibiting());
        assert_eq!(fixture.borrow().shared.count(), 0);
        assert_eq!(
            fixture.borrow().backend.writes,
            vec![true, host_baseline, true, host_baseline]
        );

        // Dropping after release does not issue a duplicate release.
        let releases_before_drop = fixture.borrow().release_calls;
        drop(view_a);
        assert_eq!(fixture.borrow().release_calls, releases_before_drop);
        assert_eq!(fixture.borrow().shared.count(), 0);
    }
}

#[test]
fn controller_resigned_before_attach_and_soft_failure_recovery() {
    let fixture = SharedFixture::new(false);
    fixture.borrow_mut().backend.fail_read = Some("UIApplication unavailable");

    let mut view = Controller::new(true, SharedOps(Rc::clone(&fixture)));
    view.set_active(false);
    view.set_visible(true);
    // Still inactive, so no acquire attempt yet.
    assert_eq!(fixture.borrow().acquire_calls, 0);

    // Becoming active attempts acquire and fails softly without retry spam or spurious release.
    view.set_active(true);
    assert!(view.requested());
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);
    assert_eq!(fixture.borrow().shared.count(), 0);

    view.set_requested(true);
    assert_eq!(fixture.borrow().acquire_calls, 1);

    // Hide/show after backend recovers retries cleanly; drop releases once.
    fixture.borrow_mut().backend.fail_read = None;
    view.set_visible(false);
    assert_eq!(fixture.borrow().release_calls, 0);

    view.set_visible(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 2);
    assert_eq!(fixture.borrow().shared.count(), 1);

    drop(view);
    assert_eq!(fixture.borrow().release_calls, 1);
    assert_eq!(fixture.borrow().shared.count(), 0);
    assert!(!fixture.borrow().backend.value);
}

#[test]
fn controller_tracks_host_pause_and_app_background_independently() {
    assert_eq!(LifecycleSignal::from_background(true, true), LifecycleSignal::HostPaused(true));
    assert_eq!(LifecycleSignal::from_background(false, true), LifecycleSignal::HostPaused(false));
    assert_eq!(LifecycleSignal::from_background(true, false), LifecycleSignal::AppBackgrounded(true));
    assert_eq!(LifecycleSignal::from_background(false, false), LifecycleSignal::AppBackgrounded(false));
    assert!(!LifecycleSignal::HostPaused(true).may_resume());
    assert!(!LifecycleSignal::AppBackgrounded(true).may_resume());
    assert!(!LifecycleSignal::AppActive(false).may_resume());
    assert!(LifecycleSignal::HostPaused(false).may_resume());
    assert!(LifecycleSignal::AppBackgrounded(false).may_resume());
    assert!(LifecycleSignal::AppActive(true).may_resume());

    let fixture = SharedFixture::new(false);
    let mut view = Controller::new(true, SharedOps(Rc::clone(&fixture)));
    view.set_visible(true);
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);

    // pause -> background -> foreground (even with SetVisible(true) + BecomeActive) keeps the hold
    // released until an explicit host resume.
    view.set_visible(false);
    view.apply_lifecycle(LifecycleSignal::HostPaused(true));
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().release_calls, 1);

    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(true));
    view.set_visible(true);
    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(false));
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);

    view.apply_lifecycle(LifecycleSignal::AppActive(false));
    view.apply_lifecycle(LifecycleSignal::AppActive(true));
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 1);

    // Explicit resume re-acquires without requiring a fresh SetVisible(true).
    view.apply_lifecycle(LifecycleSignal::HostPaused(false));
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 2);

    // pause -> resign -> background -> foreground -> become_active -> resume.
    view.set_visible(false);
    view.apply_lifecycle(LifecycleSignal::HostPaused(true));
    view.apply_lifecycle(LifecycleSignal::AppActive(false));
    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(true));
    view.set_visible(true);
    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(false));
    view.apply_lifecycle(LifecycleSignal::AppActive(true));
    assert!(!view.is_inhibiting());
    view.apply_lifecycle(LifecycleSignal::HostPaused(false));
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 3);

    // pause -> background -> resume stays released while the app is still backgrounded, then
    // re-acquires on app foreground.
    view.set_visible(false);
    view.apply_lifecycle(LifecycleSignal::HostPaused(true));
    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(true));
    view.set_visible(true);
    view.apply_lifecycle(LifecycleSignal::HostPaused(false));
    assert!(!view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 3);

    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(false));
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 4);

    // App background followed directly by BecomeActive (without WillEnterForeground) re-acquires
    // when the host has not paused the view.
    view.set_visible(false);
    view.apply_lifecycle(LifecycleSignal::AppBackgrounded(true));
    view.set_visible(true);
    view.apply_lifecycle(LifecycleSignal::AppActive(true));
    assert!(view.is_inhibiting());
    assert_eq!(fixture.borrow().acquire_calls, 5);
}

#[test]
fn pause_origin_tracker_preserves_origins_across_deferral_replay_and_views() {
    let mut tracker = PauseOriginTracker::new();
    assert!(tracker.is_empty());
    assert!(!tracker.take_next_host());
    tracker.mark_next_host();
    assert!(!tracker.is_empty());
    assert!(tracker.take_next_host());
    assert!(!tracker.take_next_host());

    // Reentrant host pause deferred inside an active app event stays isolated in FIFO order.
    tracker.enqueue(1, false, true);
    assert!(!tracker.pop_running(1));
    tracker.enter_step(1);
    tracker.enqueue(1, true, false);
    tracker.finish_enqueue(1, false);
    tracker.enqueue(2, true, true);
    assert!(tracker.pop_running(2));
    tracker.finish_enqueue(2, true);
    tracker.leave_step(1);
    assert!(tracker.pop_running(1));
    tracker.finish_enqueue(1, true);
    assert!(tracker.is_empty());

    // Events deferred under guard_read (step_depth == 0, inner borrowed, ran == false) replay
    // through step_view_retained (from_host == false) with their original host/app origins intact,
    // even when an interleaved host event arrives mid-replay.
    tracker.enqueue(1, true, false);
    tracker.finish_enqueue(1, false);
    tracker.enqueue(1, false, false);
    tracker.finish_enqueue(1, false);

    tracker.enqueue(1, false, true);
    assert!(tracker.pop_running(1));
    tracker.enter_step(1);
    tracker.enqueue(1, true, false);
    tracker.finish_enqueue(1, false);
    tracker.leave_step(1);
    assert!(tracker.pop_running(1));
    tracker.finish_enqueue(1, true);

    tracker.enqueue(1, false, true);
    assert!(!tracker.pop_running(1));
    tracker.finish_enqueue(1, true);
    assert!(tracker.is_empty());

    // Destroy clears any pending origins without leaking.
    tracker.enqueue(9, true, false);
    tracker.finish_enqueue(9, false);
    assert!(!tracker.is_empty());
    tracker.clear(9);
    assert!(tracker.is_empty());
}

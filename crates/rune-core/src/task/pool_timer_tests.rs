use std::io;
#[cfg(panic = "unwind")]
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError, mpsc};
use std::time::Duration;

use super::super::{KEEP_IDLE_EXIT, KeepPolicy, Pool, PoolHandle, TaskName, TidyHook};
use super::{
    TimerGuard, TimerGuardState, TimerState, TimerThread, push_delayed, spawn_timer_thread_with,
};

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

fn test_pool(linger: Duration) -> PoolHandle {
    PoolHandle::Owned(Arc::new(Pool::new(
        KeepPolicy::Explicit { keep: 0 },
        linger,
        Some(KEEP_IDLE_EXIT),
        crate::task::IDLE,
        crate::task::IDLE_MIN_GAP,
        TidyHook::Custom(None),
    )))
}

fn try_lock_timer(pool: &PoolHandle) -> Option<MutexGuard<'_, TimerState>> {
    match pool.timer.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = crate::time::now() + timeout;
    while !pred() {
        if crate::time::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

fn armed_guard(pool: &PoolHandle, id: u64, allow_replace: bool) -> TimerGuard {
    TimerGuard {
        pool: pool.clone(),
        id,
        state: TimerGuardState::Armed { allow_replace },
    }
}

fn drop_probe(
    pool: &PoolHandle,
) -> (DropProbe, Arc<AtomicBool>, Arc<Mutex<Option<TimerThread>>>) {
    let unlocked = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(Mutex::new(None));
    let probe = DropProbe {
        pool: pool.clone(),
        unlocked: Arc::clone(&unlocked),
        observed_state: Arc::clone(&observed),
    };
    (probe, unlocked, observed)
}

fn wait_idle(pool: &PoolHandle) {
    assert!(
        wait_until(TEST_TIMEOUT, || {
            pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
        }),
        "expected timer thread and pool workers to retire within {TEST_TIMEOUT:?}",
    );
}

struct TestLatch {
    open: Mutex<bool>,
    cond: Condvar,
}

struct LatchGuard(Arc<TestLatch>);

impl Drop for LatchGuard {
    fn drop(&mut self) {
        self.0.open();
    }
}

impl TestLatch {
    fn new() -> Arc<Self> {
        Arc::new(Self { open: Mutex::new(false), cond: Condvar::new() })
    }

    fn guard(self: &Arc<Self>) -> LatchGuard {
        LatchGuard(Arc::clone(self))
    }

    fn open(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        *open = true;
        drop(open);
        self.cond.notify_all();
    }

    fn wait(&self, label: &str) {
        let deadline = crate::time::now() + TEST_TIMEOUT;
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            let now = crate::time::now();
            if now >= deadline {
                panic!("{label}: timed out after {TEST_TIMEOUT:?}");
            }
            open = self
                .cond
                .wait_timeout(open, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

struct GateState {
    arrived: usize,
    aborted: bool,
}

struct TestGate {
    total: usize,
    state: Mutex<GateState>,
    cond: Condvar,
}

struct GateGuard(Arc<TestGate>);

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl TestGate {
    fn new(total: usize) -> Arc<Self> {
        Arc::new(Self {
            total,
            state: Mutex::new(GateState { arrived: 0, aborted: false }),
            cond: Condvar::new(),
        })
    }

    fn guard(self: &Arc<Self>) -> GateGuard {
        GateGuard(Arc::clone(self))
    }

    fn abort(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.aborted = true;
        drop(s);
        self.cond.notify_all();
    }

    fn wait(&self, label: &str) {
        let deadline = crate::time::now() + TEST_TIMEOUT;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.arrived += 1;
        if s.arrived >= self.total {
            drop(s);
            self.cond.notify_all();
            return;
        }
        while s.arrived < self.total && !s.aborted {
            let now = crate::time::now();
            if now >= deadline {
                s.aborted = true;
                drop(s);
                self.cond.notify_all();
                panic!("{label}: timed out after {TEST_TIMEOUT:?}");
            }
            s = self
                .cond
                .wait_timeout(s, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

struct TimedHandle<T> {
    handle: Option<std::thread::JoinHandle<()>>,
    done: mpsc::Receiver<std::thread::Result<T>>,
}

#[cfg(panic = "unwind")]
fn spawn_timed<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> TimedHandle<T> {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        tx.send(catch_unwind(AssertUnwindSafe(f))).ok();
    });
    TimedHandle { handle: Some(handle), done: rx }
}

#[cfg(not(panic = "unwind"))]
fn spawn_timed<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> TimedHandle<T> {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        tx.send(Ok(f())).ok();
    });
    TimedHandle { handle: Some(handle), done: rx }
}

impl<T> TimedHandle<T> {
    fn join(mut self, label: &str) -> T {
        let outcome = self
            .done
            .recv_timeout(TEST_TIMEOUT)
            .unwrap_or_else(|_| panic!("{label}: thread did not finish within {TEST_TIMEOUT:?}"));
        if let Some(handle) = self.handle.take() {
            handle.join().expect("timed helper catches panics internally");
        }
        match outcome {
            Ok(val) => val,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

/// Launches `count` threads synchronized on a shared gate, calls `make(i)` on each after the gate
/// opens, and waits until all `count` threads have entered their body.
fn launch_burst<T, F>(count: usize, make: F) -> Vec<TimedHandle<T>>
where
    T: Send + 'static,
    F: Fn(usize) -> Box<dyn FnOnce() -> T + Send>,
{
    let gate = TestGate::new(count + 1);
    let _gate_guard = gate.guard();
    let arrived = Arc::new(AtomicUsize::new(0));
    let handles: Vec<_> = (0..count)
        .map(|i| {
            let gate = Arc::clone(&gate);
            let arrived = Arc::clone(&arrived);
            let work = make(i);
            spawn_timed(move || {
                gate.wait("burst start gate");
                arrived.fetch_add(1, Ordering::SeqCst);
                work()
            })
        })
        .collect();
    gate.wait("open burst gate");
    assert!(wait_until(TEST_TIMEOUT, || arrived.load(Ordering::SeqCst) == count));
    // Give newly released threads a brief slice to enter `timer_cond.wait(t)` before returning.
    std::thread::sleep(Duration::from_millis(20));
    handles
}

struct DropProbe {
    pool: PoolHandle,
    unlocked: Arc<AtomicBool>,
    observed_state: Arc<Mutex<Option<TimerThread>>>,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        if let Some(t) = try_lock_timer(&self.pool) {
            self.unlocked.store(true, Ordering::SeqCst);
            *self.observed_state.lock().unwrap_or_else(|e| e.into_inner()) = Some(t.thread);
        }
    }
}

struct ReentrantDrop {
    pool: PoolHandle,
    tx: Option<mpsc::Sender<u8>>,
    value: u8,
    observed_state: Option<Arc<Mutex<Option<TimerThread>>>>,
}

impl Drop for ReentrantDrop {
    fn drop(&mut self) {
        if let Some(slot) = &self.observed_state {
            if let Some(t) = try_lock_timer(&self.pool) {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(t.thread);
            }
        }
        if let Some(tx) = self.tx.take() {
            let value = self.value;
            self.pool
                .run_after("reentrant".into(), Duration::from_millis(20), Box::new(move || {
                    tx.send(value).ok();
                }))
                .expect("re-entrant run_after after Stopped should succeed");
        }
    }
}

#[test]
fn cold_run_after_spawns_unlocked_and_respawns_after_linger() {
    let pool = test_pool(Duration::from_millis(50));

    for round in 0..2u64 {
        let (tx, rx) = mpsc::channel();
        let saw_unlocked = Arc::new(AtomicBool::new(false));
        let saw_spawning = Arc::new(AtomicBool::new(false));
        let check_pool = pool.clone();
        let check_unlocked = Arc::clone(&saw_unlocked);
        let check_spawning = Arc::clone(&saw_spawning);

        pool.run_after_with(
            format!("cold-{round}").into(),
            Duration::from_millis(20),
            Box::new(move || { tx.send(round).ok(); }),
            move |handle, id, allow_replace| {
                assert_eq!(id, round);
                assert!(allow_replace);
                if let Some(t) = try_lock_timer(&check_pool) {
                    check_unlocked.store(true, Ordering::SeqCst);
                    check_spawning.store(t.thread == TimerThread::Spawning(id), Ordering::SeqCst);
                }
                spawn_timer_thread_with(handle, id, allow_replace)
            },
        )
        .expect("cold run_after should succeed");

        assert!(saw_unlocked.load(Ordering::SeqCst));
        assert!(saw_spawning.load(Ordering::SeqCst));
        assert!(pool.timer_running());
        assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), round);
        wait_idle(&pool);
        assert_eq!(pool.lock_timer().pending.capacity(), 0);
    }
}

#[test]
fn concurrent_burst_during_spawning_waits_unlocked_and_spawns_once() {
    const BURST: usize = 16;
    let pool = test_pool(Duration::from_millis(120));
    let (entered, release) = (TestLatch::new(), TestLatch::new());
    let (_entered_guard, _release_guard) = (entered.guard(), release.guard());
    let spawn_count = Arc::new(AtomicUsize::new(0));
    let fired = Arc::new(AtomicUsize::new(0));

    let first = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let spawn_count = Arc::clone(&spawn_count);
        let fired = Arc::clone(&fired);
        spawn_timed(move || {
            // Later deadline than every burst caller so committing `Running(id)` must wake both
            // the worker and waiting callers without relying on `is_earliest`.
            pool.run_after_with(
                "first-late".into(),
                Duration::from_millis(100),
                Box::new(move || { fired.fetch_add(1, Ordering::SeqCst); }),
                move |handle, id, allow_replace| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    entered.open();
                    release.wait("release initial timer spawn");
                    spawn_timer_thread_with(handle, id, allow_replace)
                },
            )
        })
    };
    entered.wait("initial spawn entered");

    let waiters = launch_burst(BURST, |i| {
        let pool = pool.clone();
        let spawn_count = Arc::clone(&spawn_count);
        let fired = Arc::clone(&fired);
        Box::new(move || {
            pool.run_after_with(
                format!("burst-{i}").into(),
                Duration::from_millis(u64::try_from((i % 5 + 1) * 10).unwrap()),
                Box::new(move || { fired.fetch_add(1, Ordering::SeqCst); }),
                move |_, _, _| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    Err(io::Error::other("unexpected concurrent timer spawn"))
                },
            )
        })
    });

    assert!(wait_until(TEST_TIMEOUT, || try_lock_timer(&pool).is_some()));
    assert_eq!(pool.pending_timers(), 0);
    assert!(matches!(pool.lock_timer().thread, TimerThread::Spawning(_)));
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);

    release.open();
    first
        .join("initial caller")
        .expect("initial caller should commit after spawn release");
    for (i, waiter) in waiters.into_iter().enumerate() {
        waiter
            .join(&format!("burst caller {i}"))
            .expect("waiting caller should succeed once Running(id) commits");
    }

    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    assert!(
        wait_until(TEST_TIMEOUT, || fired.load(Ordering::SeqCst) == BURST + 1),
        "expected all {} delayed jobs to fire, got {}",
        BURST + 1,
        fired.load(Ordering::SeqCst),
    );
    wait_idle(&pool);
}

#[test]
fn timer_worker_stays_parked_while_spawning_even_past_linger() {
    let pool = test_pool(Duration::from_millis(15));
    let worker_started = TestLatch::new();
    let (worker_tx, worker_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let check_pool = pool.clone();

    pool.run_after_with(
        "after-park".into(),
        Duration::from_millis(50),
        Box::new(move || { done_tx.send(()).ok(); }),
        move |handle, id, allow_replace| {
            let started = Arc::clone(&worker_started);
            let worker = spawn_timed(move || {
                let _started_guard = started.guard();
                handle.timer_worker_with_startup(id, allow_replace, move || started.open());
            });
            worker_started.wait("timer worker entered startup");
            // Wait well past the 15 ms linger while `t.thread` stays `Spawning(id)`.
            std::thread::sleep(Duration::from_millis(80));
            assert_eq!(check_pool.lock_timer().thread, TimerThread::Spawning(id));
            assert!(
                worker.done.try_recv().is_err(),
                "timer worker must stay parked instead of exiting while Spawning",
            );
            worker_tx.send(worker).expect("send worker handle");
            Ok(())
        },
    )
    .expect("run_after_with should commit parked worker");

    done_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("parked timer worker should wake and fire job after Running");
    worker_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("receive worker handle")
        .join("timer worker retires after linger");
    wait_idle(&pool);
}

#[test]
fn spawn_failure_releases_before_drop_and_strands_no_waiters() {
    let pool = test_pool(Duration::from_millis(120));

    // Part A: `Spawning(id) -> Stopped` is released before dropping `work` outside `self.timer`.
    let (probe, unlocked, observed) = drop_probe(&pool);
    let err = pool
        .run_after_with(
            "fail-empty".into(),
            Duration::from_millis(20),
            Box::new(move || drop(probe)),
            |_, _, _| Err(io::Error::new(io::ErrorKind::WouldBlock, "no threads")),
        )
        .expect_err("spawn failure should return error");
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert!(unlocked.load(Ordering::SeqCst));
    assert_eq!(*observed.lock().unwrap_or_else(|e| e.into_inner()), Some(TimerThread::Stopped));
    assert_eq!(pool.pending_timers(), 0);

    // Part B: re-entrant `run_after` inside `work::drop` observes `Stopped` and does not deadlock.
    let (re_tx, re_rx) = mpsc::channel();
    let reentrant = ReentrantDrop {
        pool: pool.clone(),
        tx: Some(re_tx),
        value: 9,
        observed_state: None,
    };
    let err = pool
        .run_after_with(
            "fail-reentrant".into(),
            Duration::from_millis(20),
            Box::new(move || drop(reentrant)),
            |_, _, _| Err(io::Error::new(io::ErrorKind::WouldBlock, "transient")),
        )
        .expect_err("outer call still returns its own spawn error");
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(re_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 9);
    wait_idle(&pool);

    // Part C: persistent spawn failure rejects every concurrent caller with 0 stranded timers.
    const WAITERS: usize = 8;
    let (entered, release) = (TestLatch::new(), TestLatch::new());
    let (_eg, _rg) = (entered.guard(), release.guard());
    let fails = Arc::new(AtomicUsize::new(0));
    let first = {
        let (p, e, r, f) = (
            pool.clone(),
            Arc::clone(&entered),
            Arc::clone(&release),
            Arc::clone(&fails),
        );
        spawn_timed(move || {
            p.run_after_with(
                "p0".into(),
                Duration::from_millis(50),
                Box::new(|| {}),
                move |_, _, _| {
                f.fetch_add(1, Ordering::SeqCst);
                e.open();
                r.wait("release persistent failure");
                Err(io::Error::new(io::ErrorKind::WouldBlock, "full"))
            })
        })
    };
    entered.wait("persistent spawn entered");
    let waiters = launch_burst(WAITERS, |i| {
        let (p, f) = (pool.clone(), Arc::clone(&fails));
        Box::new(move || {
            p.run_after_with(
                format!("p-{i}").into(),
                Duration::from_millis(50),
                Box::new(|| {}),
                move |_, _, _| {
                f.fetch_add(1, Ordering::SeqCst);
                Err(io::Error::new(io::ErrorKind::WouldBlock, "still full"))
            })
        })
    });
    assert_eq!(pool.pending_timers(), 0);
    release.open();
    assert_eq!(first.join("p0").expect_err("must fail").kind(), io::ErrorKind::WouldBlock);
    for (i, w) in waiters.into_iter().enumerate() {
        assert_eq!(
            w.join(&format!("p-{i}")).expect_err("must fail").kind(),
            io::ErrorKind::WouldBlock,
        );
    }
    assert_eq!(fails.load(Ordering::SeqCst), WAITERS + 1);
    assert_eq!(pool.pending_timers(), 0);
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    // Part D: transient initial failure wakes waiting callers; one spawns and all waiters run.
    let (entered, release) = (TestLatch::new(), TestLatch::new());
    let (_eg, _rg) = (entered.guard(), release.guard());
    let attempts = Arc::new(AtomicUsize::new(0));
    let fired = Arc::new(AtomicUsize::new(0));
    let first = {
        let (p, e, r, a) = (
            pool.clone(),
            Arc::clone(&entered),
            Arc::clone(&release),
            Arc::clone(&attempts),
        );
        spawn_timed(move || {
            p.run_after_with(
                "t0".into(),
                Duration::from_millis(80),
                Box::new(|| {}),
                move |_, _, _| {
                a.fetch_add(1, Ordering::SeqCst);
                e.open();
                r.wait("release transient failure");
                Err(io::Error::new(io::ErrorKind::WouldBlock, "transient"))
            })
        })
    };
    entered.wait("transient spawn entered");
    let waiters = launch_burst(WAITERS, |i| {
        let (p, a, fired) = (pool.clone(), Arc::clone(&attempts), Arc::clone(&fired));
        Box::new(move || {
            p.run_after_with(
                format!("t-{i}").into(),
                Duration::from_millis(80),
                Box::new(move || { fired.fetch_add(1, Ordering::SeqCst); }),
                move |h, id, ar| {
                    a.fetch_add(1, Ordering::SeqCst);
                    spawn_timer_thread_with(h, id, ar)
                },
            )
        })
    });
    release.open();
    assert_eq!(first.join("t0").expect_err("must fail").kind(), io::ErrorKind::WouldBlock);
    for (i, w) in waiters.into_iter().enumerate() {
        w.join(&format!("t-{i}")).expect("waiter should recover after transient failure");
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(wait_until(TEST_TIMEOUT, || fired.load(Ordering::SeqCst) == WAITERS));
    wait_idle(&pool);
}

#[test]
fn timer_guard_drop_respawns_unlocked_and_respects_allow_replace_and_id() {
    let pool = test_pool(Duration::from_millis(50));
    let (tx, rx) = mpsc::channel();
    {
        let mut t = pool.lock_timer();
        t.next_gen = 1;
        t.thread = TimerThread::Running(0);
        push_delayed(
            &mut t,
            crate::time::now() + Duration::from_millis(20),
            (
                TaskName::from("guard-pending"),
                Box::new(move || { tx.send(77u8).ok(); }),
            ),
        );
    }

    // Matching `id` with `allow_replace = true`: spawn runs unlocked with `Spawning(next_id)` and
    // `allow_replace = false`; failure rolls back to `Stopped`.
    let check_pool = pool.clone();
    let mut guard = armed_guard(&pool, 0, true);
    guard.drop_with(move |_, next_id, allow_replace| {
        assert_ne!(next_id, 0);
        assert!(!allow_replace);
        let t = try_lock_timer(&check_pool)
            .expect("TimerGuard respawn must drop self.timer before spawning");
        assert_eq!(t.thread, TimerThread::Spawning(next_id));
        Err(io::Error::new(io::ErrorKind::WouldBlock, "respawn failed"))
    });
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    // Succeeding respawn drains the pending job and retires cleanly.
    pool.lock_timer().thread = TimerThread::Running(2);
    pool.lock_timer().next_gen = 3;
    let mut guard = armed_guard(&pool, 2, true);
    guard.drop_with(spawn_timer_thread_with);
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 77);
    wait_idle(&pool);

    // Stale `id` never mutates `Running(cur)` or `Spawning(cur)`.
    {
        let mut t = pool.lock_timer();
        t.thread = TimerThread::Running(9);
        push_delayed(
            &mut t,
            crate::time::now() + Duration::from_secs(10),
            (TaskName::from("owned-by-9"), Box::new(|| {})),
        );
    }
    let mut stale = armed_guard(&pool, 1, true);
    stale.drop_with(|_, _, _| panic!("stale guard must not respawn"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Running(9));

    pool.lock_timer().thread = TimerThread::Spawning(9);
    let mut stale_spawning = armed_guard(&pool, 1, true);
    stale_spawning.drop_with(|_, _, _| panic!("stale guard must not touch Spawning(9)"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Spawning(9));

    // `allow_replace = false`, empty `pending`, and `Disarmed` never respawn.
    pool.lock_timer().thread = TimerThread::Running(9);
    let mut no_replace = armed_guard(&pool, 9, false);
    no_replace.drop_with(|_, _, _| panic!("must not respawn when allow_replace is false"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    pool.lock_timer().pending.clear();

    pool.lock_timer().thread = TimerThread::Running(10);
    let mut empty = armed_guard(&pool, 10, true);
    empty.drop_with(|_, _, _| panic!("must not respawn when pending is empty"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    pool.lock_timer().thread = TimerThread::Running(11);
    let mut disarmed = TimerGuard { pool: pool.clone(), id: 11, state: TimerGuardState::Disarmed };
    disarmed.drop_with(|_, _, _| panic!("disarmed guard must not spawn"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Running(11));
    pool.lock_timer().thread = TimerThread::Stopped;
}

#[cfg(panic = "unwind")]
#[test]
fn panicking_spawn_and_guard_respawn_reset_to_stopped() {
    let pool = test_pool(Duration::from_millis(50));
    let (probe, unlocked, observed) = drop_probe(&pool);

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        pool.run_after_with(
            "panic-spawn".into(),
            Duration::from_millis(20),
            Box::new(move || drop(probe)),
            |_, _, _| panic!("simulated timer spawn panic"),
        )
        .is_ok()
    }));
    assert!(outcome.is_err());
    assert!(unlocked.load(Ordering::SeqCst));
    assert_eq!(*observed.lock().unwrap_or_else(|e| e.into_inner()), Some(TimerThread::Stopped));
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    assert_eq!(pool.pending_timers(), 0);

    // Panicking `TimerGuard::drop_with` replacement also rolls back `Spawning(id) -> Stopped`.
    {
        let mut t = pool.lock_timer();
        t.thread = TimerThread::Running(0);
        push_delayed(
            &mut t,
            crate::time::now() + Duration::from_secs(10),
            (TaskName::from("guard-panic"), Box::new(|| {})),
        );
    }
    let guard_panic = catch_unwind(AssertUnwindSafe(|| {
        let mut guard = armed_guard(&pool, 0, true);
        guard.drop_with(|_, _, _| panic!("simulated guard respawn panic"));
    }));
    assert!(guard_panic.is_err());
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    pool.lock_timer().pending.clear();

    let (tx, rx) = mpsc::channel();
    pool.run_after(
        "after-panic".into(),
        Duration::from_millis(20),
        Box::new(move || { tx.send(4u8).ok(); }),
    )
    .expect("pool timer should recover after panicking spawn");
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 4);
    wait_idle(&pool);
}

#[cfg(panic = "unwind")]
#[test]
fn early_worker_unwind_during_spawning_retries_once_with_new_id() {
    let pool = test_pool(Duration::from_millis(50));
    let (tx, rx) = mpsc::channel();
    let seen_ids = Arc::new(Mutex::new(Vec::new()));
    let seen_ids_in_spawn = Arc::clone(&seen_ids);
    let check_pool = pool.clone();

    pool.run_after_with(
        "primary".into(),
        Duration::from_millis(20),
        Box::new(move || { tx.send(10u8).ok(); }),
        move |handle, id, allow_replace| {
            let attempt = {
                let mut ids = seen_ids_in_spawn.lock().unwrap_or_else(|e| e.into_inner());
                let n = ids.len();
                ids.push(id);
                n
            };
            if attempt == 0 {
                assert!(allow_replace);
                let unwound = catch_unwind(AssertUnwindSafe(|| {
                    handle.timer_worker_with_startup(id, allow_replace, || {
                        panic!("simulated startup unwind");
                    });
                }));
                assert!(unwound.is_err());
                assert_eq!(check_pool.lock_timer().thread, TimerThread::SpawnExited(id));
                Ok(())
            } else {
                assert!(!allow_replace);
                assert!(try_lock_timer(&check_pool).is_some());
                spawn_timer_thread_with(handle, id, allow_replace)
            }
        },
    )
    .expect("replacement worker should complete run_after_with");

    let ids = seen_ids.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 10);
    wait_idle(&pool);

    // Both initial and replacement workers unwind before commit: stop after 2 attempts.
    let (probe, unlocked, observed) = drop_probe(&pool);
    let double_attempts = Arc::new(AtomicUsize::new(0));
    let double_attempts_in_spawn = Arc::clone(&double_attempts);

    let err = pool
        .run_after_with(
            "double-unwind".into(),
            Duration::from_millis(20),
            Box::new(move || drop(probe)),
            move |handle, id, allow_replace| {
                double_attempts_in_spawn.fetch_add(1, Ordering::SeqCst);
                assert!(
                    catch_unwind(AssertUnwindSafe(|| {
                        handle.timer_worker_with_startup(id, allow_replace, || {
                            panic!("persistent startup unwind");
                        });
                    }))
                    .is_err()
                );
                Ok(())
            },
        )
        .expect_err("double startup unwind should return error");
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert_eq!(double_attempts.load(Ordering::SeqCst), 2);
    assert!(unlocked.load(Ordering::SeqCst));
    assert_eq!(*observed.lock().unwrap_or_else(|e| e.into_inner()), Some(TimerThread::Stopped));
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
}

#[cfg(panic = "unwind")]
#[test]
fn aborted_spawner_worker_cannot_match_or_clobber_newer_reservation() {
    let pool = test_pool(Duration::from_millis(50));

    // Part A: worker already parked inside `timer_cond.wait(t)` on `Spawning(id)` wakes and exits
    // cleanly when spawner unwinds (`TimerSpawnGuard::drop` calls `notify_all()`).
    let parked_started = TestLatch::new();
    let (parked_tx, parked_rx) = mpsc::channel();
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        pool.run_after_with(
            "parked-abort".into(),
            Duration::from_millis(20),
            Box::new(|| {}),
            move |h, id, ar| {
                let s = Arc::clone(&parked_started);
                let w = spawn_timed(move || {
                    let _g = s.guard();
                    h.timer_worker_with_startup(id, ar, move || s.open());
                });
                parked_started.wait("parked worker started");
                std::thread::sleep(Duration::from_millis(20));
                parked_tx.send(w).expect("send parked worker");
                panic!("abort while worker parked");
            },
        )
        .is_ok()
    }));
    assert!(unwound.is_err());
    parked_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("receive parked worker")
        .join("parked worker exits on spawner unwind");
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    // Part B: deterministic ABA (`Spawning(id1) -> Stopped -> Running(id2)`). Worker 1 is held on
    // `w1_release` until caller 2 commits `Running(id2)` with worker 2 paused in startup.
    let (w1_started, w1_release) = (TestLatch::new(), TestLatch::new());
    let (_w1_rg, w1_rel) = (w1_release.guard(), Arc::clone(&w1_release));
    let (w1_tx, w1_rx) = mpsc::channel();
    let spawner1 = catch_unwind(AssertUnwindSafe(|| {
        pool.run_after_with(
            "aborted-1".into(),
            Duration::from_millis(20),
            Box::new(|| {}),
            move |handle1, id1, ar| {
                let started = Arc::clone(&w1_started);
                let release = Arc::clone(&w1_rel);
                let w1 = spawn_timed(move || {
                    let _sg = started.guard();
                    handle1.timer_worker_with_startup(id1, ar, move || {
                        started.open();
                        release.wait("release stale worker 1");
                    });
                });
                w1_started.wait("worker 1 started");
                w1_tx.send((w1, id1)).expect("send stale worker 1");
                panic!("spawner 1 unwound after creating worker 1");
            },
        )
        .is_ok()
    }));
    assert!(spawner1.is_err());
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    let (w1, id1) = w1_rx.recv_timeout(TEST_TIMEOUT).expect("receive worker 1");

    let (w2_started, w2_release) = (TestLatch::new(), TestLatch::new());
    let (_w2_rg, w2_rel) = (w2_release.guard(), Arc::clone(&w2_release));
    let (w2_tx, w2_rx) = mpsc::channel();
    let (job2_tx, job2_rx) = mpsc::channel();
    pool.run_after_with(
        "caller-2".into(),
        Duration::from_millis(10),
        Box::new(move || { job2_tx.send(22u8).ok(); }),
        move |handle2, id2, ar| {
            let started = Arc::clone(&w2_started);
            let release = Arc::clone(&w2_rel);
            let w2 = spawn_timed(move || {
                let _sg = started.guard();
                handle2.timer_worker_with_startup(id2, ar, move || {
                    started.open();
                    release.wait("release live worker 2");
                });
            });
            w2_started.wait("worker 2 started");
            w2_tx.send((w2, id2)).expect("send worker 2");
            Ok(())
        },
    )
    .expect("caller 2 should commit Running(id2)");
    let (w2, id2) = w2_rx.recv_timeout(TEST_TIMEOUT).expect("receive worker 2");
    assert_ne!(id1, id2);
    assert_eq!(pool.lock_timer().thread, TimerThread::Running(id2));

    // Even after caller 2's 10 ms deadline passes, stale worker 1 exits without dispatching or
    // clobbering `Running(id2)`.
    std::thread::sleep(Duration::from_millis(20));
    w1_release.open();
    w1.join("stale worker 1 exits without running");
    assert_eq!(pool.lock_timer().thread, TimerThread::Running(id2));
    assert_eq!(pool.pending_timers(), 1);
    assert!(job2_rx.try_recv().is_err());

    // Part C: a stale worker unwinding with `id1` while `Running(id2)` is active leaves it intact.
    let stale_handle = pool.clone();
    assert!(
        catch_unwind(AssertUnwindSafe(move || {
            stale_handle.timer_worker_with_startup(id1, true, || {
                panic!("stale worker 1b unwind");
            });
        }))
        .is_err()
    );
    assert_eq!(pool.lock_timer().thread, TimerThread::Running(id2));

    w2_release.open();
    assert_eq!(job2_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 22);
    w2.join("worker 2 retires after linger");
    wait_idle(&pool);
}

#[cfg(panic = "unwind")]
#[test]
fn retry_spawn_panic_releases_reservation_before_reentrant_drop() {
    let pool = test_pool(Duration::from_millis(50));
    let observed = Arc::new(Mutex::new(None));
    let (re_tx, re_rx) = mpsc::channel();
    let reentrant = ReentrantDrop {
        pool: pool.clone(),
        tx: Some(re_tx),
        value: 19,
        observed_state: Some(Arc::clone(&observed)),
    };
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in_spawn = Arc::clone(&attempts);
    let check_pool = pool.clone();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        pool.run_after_with(
            "retry-panic".into(),
            Duration::from_millis(20),
            Box::new(move || drop(reentrant)),
            move |handle, id, allow_replace| {
                if attempts_in_spawn.fetch_add(1, Ordering::SeqCst) == 0 {
                    assert!(allow_replace);
                    assert!(catch_unwind(AssertUnwindSafe(|| {
                        handle.timer_worker_with_startup(id, allow_replace, || {
                            panic!("early startup unwind");
                        });
                    })).is_err());
                    assert_eq!(check_pool.lock_timer().thread, TimerThread::SpawnExited(id));
                    Ok(())
                } else {
                    assert!(!allow_replace);
                    assert!(try_lock_timer(&check_pool).is_some());
                    panic!("replacement spawn panic");
                }
            },
        )
        .is_ok()
    }));
    assert!(outcome.is_err());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(*observed.lock().unwrap_or_else(|e| e.into_inner()), Some(TimerThread::Stopped));
    assert_eq!(re_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 19);
    wait_idle(&pool);
}
